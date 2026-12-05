//! B站 App gRPC 评论接口(精确移植 `src/main/api/bilibili-grpc.ts`,参考 PiliPlus 的
//! GrpcReq/GrpcHeaders 实现):
//!   POST https://grpc.biliapi.net/bilibili.main.community.reply.v1.Reply/MainList
//!
//! 为什么用它:评论"时间排序"在 Web 侧(x/v2/reply/wbi/main)匿名只给 3 条,
//! 而 App gRPC 匿名可拿全量(时间/热度都行),分页用数值 cursor,无需登录。
//!
//! 关键点(全部对照 PiliPlus 源码,字段号来自其 proto 生成文件):
//! - 请求头需要 x-bili-device-bin / metadata-bin / locale-bin 等 protobuf 元数据
//! - buvid 需先经 /x/internal/gaia-gateway/ExClimbWuzhi 激活
//! - body 为 gRPC 帧(1B 压缩标志 + 4B 大端长度 + protobuf)
//! - MainListReq{oid=1, type=2, cursor=3{next=1, mode=4}},Mode: 2=时间 3=热度
//! - MainListReply{cursor=1{next=1,isEnd=4}, replies=2, subjectControl=3{count=16}, upTop=4}
//!
//! 与 TS 的差异(行为等效):
//! - TS `http2.connect` 要求 TLS ALPN 协商为 h2(否则直接失败);Rust 用 reqwest
//!   `http2_prior_knowledge` 等价实现(同样不允许降级 HTTP/1.1)。
//! - grpc-message 的 `decodeURIComponent`:TS 遇非法 % 序列抛错(被调用方 catch 后
//!   走 Web 兜底),Rust 侧原样保留非法序列——两条路径最终都落到 Web 兜底。
//! - ReplyInfo.rpid 经 u64 精确转十进制字符串(TS `Number`→`String` 对 >2^53 的大
//!   rpid 有精度损失;id 仅作不透明键使用,无功能差异)。
//! - gRPC 响应帧压缩标志 =1 时用 flate2 MultiGzDecoder 解压(TS `gunzipSync`)。

use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use flate2::read::{DeflateDecoder, MultiGzDecoder};
use rand::Rng;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};

use crate::api::bilibili::get_cookie;
use crate::api::http::{self, HttpError, HttpResult};

/// PiliPlus 同款 App UA(android_hd 2.0.1)
pub const UA_APP: &str = "Mozilla/5.0 BiliDroid/2.0.1 (bbcallen@gmail.com) os/android model/android_hd mobi_app/android_hd build/2001100 channel/master innerVer/2001100 osVer/15 network/2";

/// buvid3 = UUIDv4(大写) + 5位数字 + 'infoc'(PiliPlus IdUtils.genBuvid3 同款格式)
pub fn gen_buvid3() -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut rng = rand::thread_rng();
    let mut u: Vec<u8> = (0..32).map(|_| HEX[rng.gen_range(0..16)]).collect();
    // 保证 v4 格式:第13位='4',第17位∈[89ab]
    // (TS: u.slice(0,12)+'4'+u.slice(13,16)+'89ab'[r]+u.slice(17) —— 等价于原地替换下标 12/16)
    u[12] = b'4';
    u[16] = b"89ab"[rng.gen_range(0..4)];
    let s = String::from_utf8(u).unwrap_or_default();
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &s[0..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..32]
    );
    format!(
        "{}{:05}infoc",
        uuid.to_uppercase(),
        rng.gen_range(0..100000u32)
    )
}

/// decodeURIComponent:%XX 解码;非法序列原样保留(TS 会抛错,由调用方兜底,行为等效)。
pub fn decode_uri_component(s: &str) -> String {
    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn gunzip_bytes(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    MultiGzDecoder::new(data).read_to_end(&mut out).ok()?;
    Some(out)
}

fn inflate_bytes(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    DeflateDecoder::new(data).read_to_end(&mut out).ok()?;
    Some(out)
}

/// 激活 buvid(匿名指纹首次使用前调一次,失败不阻塞——部分接口未激活也可用)
/// POST /x/internal/gaia-gateway/ExClimbWuzhi,payload 为 risk 指纹 JSON。
/// (TS activateBuvid;fetch 自动解压 content-encoding,reqwest 未启用 gzip feature 故手动解压)
pub async fn activate_buvid(buvid: &str) -> bool {
    // thread_rng 是 !Send,不能跨 await 持有:在同步块内一次性取完随机字节
    let mut bytes: Vec<u8> = {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let mut b: Vec<u8> = (0..32).map(|_| rng.gen_range(0..256u32) as u8).collect();
        b.extend_from_slice(&[0, 0, 0, 0, 0x49, 0x45, 0x4e, 0x44]); // IEND
        b.extend((0..4).map(|_| rng.gen_range(0..256u32) as u8));
        b
    };
    let b64 = BASE64.encode(&bytes);
    // b64.slice(b64.length - 50):取末 50 字符(base64 纯 ASCII,按字节切安全)
    let bfe9 = &b64[b64.len() - 50..];
    // TS JSON.stringify({3064:1,'39c8':...,'3c43':{...}}):JS 整数键优先升序 + 字符串键插入序,
    // serde_json(BTreeMap)键序 3064 < 39c8 < 3c43、adca < bfe9 恰好一致
    let payload = json!({
        "3064": 1,
        "39c8": "333.1387.fp.risk",
        "3c43": { "adca": "Linux", "bfe9": bfe9 },
    })
    .to_string();
    let body = json!({ "payload": payload }).to_string();
    let mut headers = HeaderMap::new();
    let mut put = |h: &mut HeaderMap, name: &'static str, value: &str| {
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(HeaderName::from_static(name), v);
        }
    };
    put(&mut headers, "user-agent", "Dart/3.6 (dart:io)");
    put(&mut headers, "accept-encoding", "gzip");
    put(&mut headers, "env", "prod");
    put(&mut headers, "app-key", "android64");
    put(&mut headers, "x-bili-aurora-zone", "sh001");
    put(&mut headers, "referer", "https://www.bilibili.com");
    put(
        &mut headers,
        "content-type",
        "application/json; charset=utf-8",
    );
    if let Ok(v) = HeaderValue::from_str(&format!("buvid3={buvid}")) {
        headers.insert(reqwest::header::COOKIE, v);
    }
    let resp = match http::client()
        .post("https://api.bilibili.com/x/internal/gaia-gateway/ExClimbWuzhi")
        .headers(headers)
        .body(body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return false,
    };
    let content_encoding = resp
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let raw = match resp.bytes().await {
        Ok(b) => b,
        Err(_) => return false,
    };
    let text = if content_encoding.contains("gzip") {
        gunzip_bytes(&raw).unwrap_or_default()
    } else if content_encoding.contains("deflate") {
        inflate_bytes(&raw).unwrap_or_default()
    } else {
        raw.to_vec()
    };
    // TS: resp.json().catch(() => ({})) → code === 0
    let json: Value = match serde_json::from_slice(&text) {
        Ok(v) => v,
        Err(_) => return false,
    };
    json.get("code").and_then(Value::as_i64) == Some(0)
}

// ============ protobuf 编码(最小实现;与 TS varint/tag/pstr/pInt/pMsg 逐字节一致) ============

/// TS varint(n):do-while,0 也输出单字节 0x00。
fn pb_varint(mut n: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

/// TS tag(f, w) = varint((f<<3)|w)
fn pb_tag(f: u32, w: u32) -> Vec<u8> {
    let mut v = Vec::new();
    pb_varint(((f << 3) | w) as u64, &mut v);
    v
}

/// TS pstr(f, s):空串返回空(字段省略)
fn pb_str(f: u32, s: &str) -> Vec<u8> {
    if s.is_empty() {
        return Vec::new();
    }
    let b = s.as_bytes();
    let mut v = pb_tag(f, 2);
    pb_varint(b.len() as u64, &mut v);
    v.extend_from_slice(b);
    v
}

/// TS pInt(f, v):0 返回空(proto3 语义,零值省略)
fn pb_int(f: u32, v: u64) -> Vec<u8> {
    if v == 0 {
        return Vec::new();
    }
    let mut out = pb_tag(f, 0);
    pb_varint(v, &mut out);
    out
}

/// TS pMsg(f, body):空 body 返回空
fn pb_msg(f: u32, body: &[u8]) -> Vec<u8> {
    if body.is_empty() {
        return Vec::new();
    }
    let mut v = pb_tag(f, 2);
    pb_varint(body.len() as u64, &mut v);
    v.extend_from_slice(body);
    v
}

fn concat_vecs(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

// ============ protobuf 解码(wire 泛用;与 TS readVarint/parseWire 对应) ============

#[derive(Debug, Clone, Default)]
struct WireField {
    f: u32,
    v: Option<u64>,
    b: Option<Vec<u8>>,
}

/// TS readVarint:越界时按当前值结束(防御,正常响应不会走到)。
fn read_varint(buf: &[u8], mut off: usize) -> (u64, usize) {
    let mut r: u64 = 0;
    let mut sh: u32 = 0;
    loop {
        if off >= buf.len() {
            return (r, off);
        }
        let b = buf[off];
        off += 1;
        r |= ((b & 0x7f) as u64) << sh;
        if b & 0x80 == 0 {
            return (r, off);
        }
        sh += 7;
        if sh >= 64 {
            // TS BigInt 位移无上限;u64 到顶后不再增长(仅防御恶意输入)
            return (r, off);
        }
    }
}

/// TS parseWire:未知 wire type(分组 3/4)直接停。
fn parse_wire(buf: &[u8]) -> Vec<WireField> {
    let mut out = Vec::new();
    let mut o = 0usize;
    while o < buf.len() {
        let (k, o1) = read_varint(buf, o);
        let f = (k >> 3) as u32;
        let w = (k & 7) as u32;
        o = o1;
        match w {
            0 => {
                let (v, o2) = read_varint(buf, o);
                out.push(WireField {
                    f,
                    v: Some(v),
                    b: None,
                });
                o = o2;
            }
            2 => {
                let (l, o2) = read_varint(buf, o);
                let n = l as usize;
                // TS subarray 越界自动截断
                let end = o2.saturating_add(n).min(buf.len());
                let start = o2.min(buf.len());
                out.push(WireField {
                    f,
                    v: None,
                    b: Some(buf[start..end].to_vec()),
                });
                o = o2.saturating_add(n);
            }
            5 => {
                out.push(WireField {
                    f,
                    ..Default::default()
                });
                o += 4;
            }
            1 => {
                out.push(WireField {
                    f,
                    ..Default::default()
                });
                o += 8;
            }
            _ => break,
        }
    }
    out
}

fn f_fields(buf: &[u8], f: u32) -> Vec<WireField> {
    parse_wire(buf).into_iter().filter(|x| x.f == f).collect()
}

fn f_str(buf: &[u8], f: u32) -> String {
    f_fields(buf, f)
        .into_iter()
        .next()
        .and_then(|x| x.b)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

fn f_int(buf: &[u8], f: u32) -> u64 {
    f_fields(buf, f)
        .into_iter()
        .next()
        .and_then(|x| x.v)
        .unwrap_or(0)
}

fn f_bool(buf: &[u8], f: u32) -> bool {
    f_fields(buf, f).iter().any(|x| x.v.unwrap_or(0) > 0)
}

fn f_msgs(buf: &[u8], f: u32) -> Vec<Vec<u8>> {
    f_fields(buf, f)
        .into_iter()
        .map(|x| x.b.unwrap_or_default())
        .collect()
}

// ============ 请求头元数据(TS buildGrpcHeaders;纯函数段公开供对拍) ============

/// x-bili-device-bin:DeviceBin(appId/build/buvid/mobiApp/platform/device/channel/
/// brand/model/osver/versionName)
pub fn device_bin(buvid: &str) -> Vec<u8> {
    concat_vecs(&[
        &pb_int(1, 5),            // appId
        &pb_int(2, 2001100),      // build
        &pb_str(3, buvid),        // buvid
        &pb_str(4, "android_hd"), // mobiApp
        &pb_str(5, "android"),    // platform
        &pb_str(6, "android"),    // device
        &pb_str(7, "master"),     // channel
        &pb_str(8, "android"),    // brand
        &pb_str(9, "android"),    // model
        &pb_str(10, "15"),        // osver
        &pb_str(13, "2.0.1"),     // versionName
    ])
}

/// x-bili-metadata-bin:MetadataBin(mobiApp/device/build/channel/buvid/platform)
pub fn metadata_bin(buvid: &str) -> Vec<u8> {
    concat_vecs(&[
        &pb_str(2, "android_hd"), // mobiApp
        &pb_str(3, "android"),    // device
        &pb_int(4, 2001100),      // build
        &pb_str(5, "master"),     // channel
        &pb_str(6, buvid),        // buvid
        &pb_str(7, "android"),    // platform
    ])
}

/// x-bili-locale-bin:LocaleBin(LanLocIds{cLang=zh, gLang=CN, sLang=Hans} ×2 +
/// ctimeZone=Asia/Shanghai)
pub fn locale_bin() -> Vec<u8> {
    let locale_ids = concat_vecs(&[&pb_str(1, "zh"), &pb_str(3, "CN"), &pb_str(2, "Hans")]);
    concat_vecs(&[
        &pb_msg(1, &locale_ids),
        &pb_msg(2, &locale_ids),
        &pb_str(4, "Asia/Shanghai"),
    ])
}

fn put_header(h: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        h.insert(HeaderName::from_static(name), v);
    }
}

/// 设备元数据请求头(x-bili-device-bin 等,与 PiliPlus GrpcHeaders 一致;TS buildGrpcHeaders)
fn build_grpc_headers(buvid: &str) -> HeaderMap {
    let device = device_bin(buvid);
    let metadata = metadata_bin(buvid);
    let locale = locale_bin();
    // TS: Math.random().toString(36).slice(2, 10) —— 8 位 base36 随机 sessionId
    const B36: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut rng = rand::thread_rng();
    let session_id: String = (0..8)
        .map(|_| B36[rng.gen_range(0..36)] as char)
        .collect();
    let fawkes = concat_vecs(&[
        &pb_str(1, "android_hd"),
        &pb_str(2, "prod"),
        &pb_str(3, &session_id),
    ]);
    let mut h = HeaderMap::new();
    put_header(&mut h, "content-type", "application/grpc");
    put_header(&mut h, "te", "trailers");
    put_header(&mut h, "grpc-encoding", "identity");
    put_header(&mut h, "grpc-accept-encoding", "gzip,identity");
    put_header(&mut h, "gzip-accept-encoding", "gzip,identity");
    put_header(&mut h, "accept-encoding", "br,gzip");
    put_header(&mut h, "user-agent", UA_APP);
    put_header(&mut h, "x-bili-gaia-vtoken", "");
    put_header(&mut h, "x-bili-aurora-zone", "");
    put_header(
        &mut h,
        "x-bili-trace-id",
        "11111111111111111111111111111111:1111111111111111:0:0",
    );
    put_header(&mut h, "buvid", buvid);
    put_header(&mut h, "bili-http-engine", "cronet");
    put_header(&mut h, "x-bili-device-bin", &BASE64.encode(&device));
    put_header(&mut h, "x-bili-network-bin", &BASE64.encode(&pb_int(1, 1))); // Network{type:WIFI}
    put_header(&mut h, "x-bili-locale-bin", &BASE64.encode(&locale));
    put_header(&mut h, "x-bili-exps-bin", "");
    put_header(&mut h, "x-bili-fawkes-req-bin", &BASE64.encode(&fawkes));
    put_header(&mut h, "x-bili-metadata-bin", &BASE64.encode(&metadata));
    h
}

// ============ 应答结构 + 解码(TS GrpcReplyItem/GrpcReplyPage/decodeReply) ============

/// gRPC 单条评论(TS GrpcReplyItem)
#[derive(Debug, Clone, PartialEq)]
pub struct GrpcReplyItem {
    pub id: String,
    pub user: String,
    pub avatar: String,
    /// 评论内容(纯文本)
    pub content: String,
    /// 发布时间(Unix 秒)
    pub time: u64,
    pub likes: u64,
    pub is_up_top: bool,
}

/// gRPC 评论分页(TS GrpcReplyPage)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GrpcReplyPage {
    pub total: u64,
    pub next: u64,
    pub is_end: bool,
    pub replies: Vec<GrpcReplyItem>,
}

/// 解析单条 ReplyInfo(gRPC;TS decodeReply):
/// member=13, content=12, control=14;id=rpid(2), user=member.uname(2),
/// avatar=member.avatar(4), content=content.message(1), time=10, likes=9,
/// isUpTop=control.12
fn decode_reply(b: &[u8]) -> GrpcReplyItem {
    let member = f_fields(b, 13)
        .into_iter()
        .next()
        .and_then(|x| x.b)
        .unwrap_or_default();
    let content = f_fields(b, 12)
        .into_iter()
        .next()
        .and_then(|x| x.b)
        .unwrap_or_default();
    let control = f_fields(b, 14).into_iter().next().and_then(|x| x.b);
    GrpcReplyItem {
        id: f_int(b, 2).to_string(),
        user: f_str(&member, 2),
        avatar: f_str(&member, 4),
        content: f_str(&content, 1),
        time: f_int(b, 10),
        likes: f_int(b, 9),
        is_up_top: control.map(|c| f_bool(&c, 12)).unwrap_or(false),
    }
}

/// 解析 MainListReply(TS fetchReplyMain 的解析段;纯函数,供对拍):
/// cursor=1{next=1,isEnd=4}, replies=2, subjectControl=3{count=16}, upTop=4。
/// 置顶评论(upTop)排在最前(仅首页携带)。
pub fn decode_main_list_reply(proto: &[u8]) -> GrpcReplyPage {
    let cursor_buf = f_fields(proto, 1).into_iter().next().and_then(|x| x.b);
    let count_buf = f_fields(proto, 3).into_iter().next().and_then(|x| x.b);
    let mut replies: Vec<GrpcReplyItem> = Vec::new();
    // TS: for (const up of fFields(proto, 4)) { if (up.b) replies.push(decodeReply(up.b)) }
    // (Buffer 恒 truthy——w=2 字段的 b 恒存在,包括空 body)
    for up in f_fields(proto, 4) {
        if let Some(b) = up.b {
            replies.push(decode_reply(&b));
        }
    }
    for r in f_msgs(proto, 2) {
        replies.push(decode_reply(&r));
    }
    GrpcReplyPage {
        total: count_buf.as_ref().map(|b| f_int(b, 16)).unwrap_or(0),
        next: cursor_buf.as_ref().map(|b| f_int(b, 1)).unwrap_or(0),
        is_end: cursor_buf.as_ref().map(|b| f_bool(b, 4)).unwrap_or(true),
        replies,
    }
}

// ============ 请求编码(TS fetchReplyMain 的编码段;纯函数,供对拍) ============

/// MainListReq 请求体:oid=1(aid), type=2(1=视频), cursor=3{mode=4, next=1}。
/// pInt 零值省略(首页 next=0 时不发送该字段)。
pub fn encode_main_list_request(aid: u64, mode: u64, next: u64) -> Vec<u8> {
    let cursor = concat_vecs(&[&pb_int(4, mode), &pb_int(1, next)]);
    concat_vecs(&[&pb_int(1, aid), &pb_int(2, 1), &pb_msg(3, &cursor)])
}

// ============ gRPC 客户端(TS grpcCall,node:http2 → reqwest http2) ============

static GRPC_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// TS `http2.connect('https://grpc.biliapi.net')`:TLS ALPN 强制 h2,不允许 HTTP/1.1。
/// reqwest `http2_prior_knowledge` 等价。
fn grpc_client() -> &'static reqwest::Client {
    GRPC_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .http2_prior_knowledge()
            .build()
            .expect("reqwest::Client build failed")
    })
}

/// gRPC 单次调用主体(10s 总超时由 grpc_call 包裹)。
async fn grpc_call_inner(buvid: &str, req_body: &[u8]) -> HttpResult<Vec<u8>> {
    // gRPC 帧:1B 压缩标志(0=未压缩) + 4B 大端长度 + protobuf
    let mut frame = Vec::with_capacity(5 + req_body.len());
    frame.push(0u8);
    frame.extend_from_slice(&(req_body.len() as u32).to_be_bytes());
    frame.extend_from_slice(req_body);
    let mut resp = grpc_client()
        .post("https://grpc.biliapi.net/bilibili.main.community.reply.v1.Reply/MainList")
        .headers(build_grpc_headers(buvid))
        .body(frame)
        .send()
        .await?;
    let resp_headers = resp.headers().clone();
    let mut chunks: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        chunks.extend_from_slice(&chunk);
    }
    // reqwest 0.12 的 Response 不暴露 trailers;grpc-status 从响应头读取
    // (trailers-only 响应的 grpc-status 也在响应头里,行为等价)
    let trailers: Option<reqwest::header::HeaderMap> = None;
    let grpc_status = trailers
        .as_ref()
        .and_then(|t| t.get("grpc-status"))
        .or_else(|| resp_headers.get("grpc-status"));
    if let Some(gs) = grpc_status {
        let gs = gs.to_str().unwrap_or("");
        // TS: gs !== undefined && gs !== '0' → reject('grpc ' + gs + (gm ? ': ' + gm : ''))
        if gs != "0" {
            let gm_raw = trailers
                .as_ref()
                .and_then(|t| t.get("grpc-message"))
                .or_else(|| resp_headers.get("grpc-message"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let gm = decode_uri_component(gm_raw);
            return Err(HttpError(if gm.is_empty() {
                format!("grpc {gs}")
            } else {
                format!("grpc {gs}: {gm}")
            }));
        }
    }
    if chunks.len() < 5 {
        return Err(HttpError("grpc short body".to_string()));
    }
    let flag = chunks[0];
    let len = u32::from_be_bytes([chunks[1], chunks[2], chunks[3], chunks[4]]) as usize;
    // TS subarray(5, 5+len) 越界自动截断
    let end = 5usize.saturating_add(len).min(chunks.len());
    let mut proto = chunks[5.min(chunks.len())..end].to_vec();
    if flag == 1 {
        // TS zlib.gunzipSync
        proto = gunzip_bytes(&proto).ok_or_else(|| HttpError("grpc gunzip failed".to_string()))?;
    }
    Ok(proto)
}

/// gRPC 单次调用(10s 超时),grpc-status != 0 时报错(带服务端消息)。
async fn grpc_call(buvid: &str, req_body: &[u8]) -> HttpResult<Vec<u8>> {
    match tokio::time::timeout(Duration::from_secs(10), grpc_call_inner(buvid, req_body)).await {
        Ok(inner) => inner,
        Err(_) => Err(HttpError("grpc timeout".to_string())),
    }
}

/// 评论主列表(匿名可全量)。mode: 2=时间 3=热度;next=数值游标,首页传 0。
/// 失败报错由调用方兜底走 Web 接口。(TS fetchReplyMain)
pub async fn fetch_reply_main(
    aid: u64,
    mode: u64,
    next: u64,
    buvid: &str,
) -> HttpResult<GrpcReplyPage> {
    let req_body = encode_main_list_request(aid, mode, next);
    let proto = grpc_call(buvid, &req_body).await?;
    Ok(decode_main_list_reply(&proto))
}

// ============ 评论页归一化(供 commands 接线;与 Web 路径 CommentItem 形状一致) ============

/// gRPC 评论单页 → 归一化评论(ipc.ts `api:comments` 消费的形状):
/// `{ total, hasMore, next, isEnd, comments: [{ id, user, avatar, content, time, likes }] }`
/// - `avid_or_oid`:评论区 aid/oid
/// - `page_index`:gRPC 数值游标(首页传 0,后续页传上一页返回的 `next`)
/// - `mode`:2=按时间 3=按热度
/// - `time` 已乘 1000 转毫秒(与 Web/网易云评论时间单位一致)
pub async fn grpc_video_comments(avid_or_oid: i64, page_index: i64, mode: i64) -> HttpResult<Value> {
    let buvid = get_grpc_buvid();
    let page = fetch_reply_main(
        avid_or_oid.max(0) as u64,
        mode.max(0) as u64,
        page_index.max(0) as u64,
        &buvid,
    )
    .await?;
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
    Ok(json!({
        "total": page.total,
        "hasMore": !page.is_end && !comments.is_empty(),
        "next": page.next,
        "isEnd": page.is_end,
        "comments": comments,
    }))
}

// ============ 设备指纹(TS bilibili.ts 798-811 getGrpcBuvid) ============

/// gRPC 匿名评论的设备指纹:优先复用登录 cookie 里的 buvid3(稳定),否则生成。
static GRPC_BUVID: OnceLock<Mutex<String>> = OnceLock::new();
/// TS `grpcBuvidActivating`:激活只尝试一次(失败不阻塞,重启进程会再试)。
static GRPC_BUVID_ACTIVATING: OnceLock<Mutex<bool>> = OnceLock::new();

fn grpc_buvid_cell() -> &'static Mutex<String> {
    GRPC_BUVID.get_or_init(|| Mutex::new(String::new()))
}

fn grpc_activating_cell() -> &'static Mutex<bool> {
    GRPC_BUVID_ACTIVATING.get_or_init(|| Mutex::new(false))
}

/// TS: /(?:^|;\s*)buvid3=([^;]+)/.exec(biliCookie) + decodeURIComponent
fn buvid3_from_cookie(cookie: &str) -> Option<String> {
    for part in cookie.split(';') {
        let t = part.trim_start();
        if let Some(rest) = t.strip_prefix("buvid3=") {
            if !rest.is_empty() {
                return Some(decode_uri_component(rest));
            }
        }
    }
    None
}

/// TS getGrpcBuvid:取/生成 buvid;首次生成时后台异步激活一次(失败不阻塞)。
pub fn get_grpc_buvid() -> String {
    let mut cell = grpc_buvid_cell().lock().unwrap_or_else(|e| e.into_inner());
    if !cell.is_empty() {
        return cell.clone();
    }
    let buvid = match buvid3_from_cookie(&get_cookie()) {
        Some(v) => v,
        None => gen_buvid3(),
    };
    *cell = buvid.clone();
    drop(cell);
    let mut activating = grpc_activating_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !*activating {
        *activating = true;
        drop(activating);
        // TS: void activateBuvid(grpcBuvid).catch(() => {})
        let bg_buvid = buvid.clone();
        tokio::spawn(async move {
            let _ = activate_buvid(&bg_buvid).await;
        });
    }
    buvid
}
