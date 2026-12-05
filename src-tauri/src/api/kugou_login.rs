//! 酷狗扫码登录(普通版 / 概念版)—— 逐行移植自 `src/main/api/kugouLogin.ts`。
//!
//! 协议(逆向自听屿 1.2.2 实际运行代码,勿凭记忆改动):
//!  1. 生成二维码:GET `login-user.kugou.com/v2/qrcode`,`appid=1001`(生成接口固定 1001),
//!     `qrcode_txt` 里带 `appid=3116`(确认页身份),Bs 签名。
//!  2. 轮询:GET `/v2/get_userinfo_qrcode`,`appid=3116`(轮询用 3116,不是 1005),Bs 签名。
//!     状态码:`0`=过期 `1`=等待扫码 `2`=已扫待确认 `4`=成功(响应直接带 token/userid)。
//!  3. 成功后不需要任何设备注册或 token 换绑,直接保存 `{token, userid, vipToken, vipType}`。
//!
//! Bs 签名:`md5(盐 + "k=v" 串排序后拼接 + 盐)`(无 body)。
//!
//! 与 TS 的差异:TS 的 `_platform` 参数在协议层没有用到(普通版/概念版共用同一套
//! 二维码接口,身份由 `appid=3116` 决定),这里同样接收但并不改变请求;平台差异只
//! 体现在存储落到 `kugouTokens.normal` / `kugouTokens.concept` 哪个槽位。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, REFERER, USER_AGENT};
use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult};

/// Bs 签名盐(TS `SIGN_SALT`)。
pub const SIGN_SALT: &str = "NVPh5oo715z5DIWAeQlhMDsWXXQV4hwt";
const UA_KG: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const CREATE_HOST: &str = "https://login-user.kugou.com/v2/qrcode";
const POLL_HOST: &str = "https://login-user.kugou.com/v2/get_userinfo_qrcode";
const QR_TEXT_BASE: &str = "https://h5.kugou.com/apps/loginQRCode/html/index.html?appid=";
/// 生成二维码接口固定 `appid=1001`;确认页/轮询身份用概念版 `3116`(听屿原样)。
const QR_CREATE_APPID: &str = "1001";
const QR_IDENTITY_APPID: &str = "3116";
const SRC_APPID: &str = "2919";
const QR_CLIENTVER: &str = "11440";
/// TS `AbortSignal.timeout(15_000)`。
const TIMEOUT: Duration = Duration::from_secs(15);

// ============ 签名 ============

fn md5_hex(s: &str) -> String {
    use md5::{Digest, Md5};
    let mut hasher = Md5::new();
    hasher.update(s.as_bytes());
    hex::encode(hasher.finalize())
}

/// TS `webSign(params)`:把全部 query 参数的 `"k=v"` 串**排序后**拼接,夹在盐值中间 md5。
///
/// 注意:是先拼 `"k=v"` 再对整串排序(与 Rs 的"先按 key 排序"不同)。
/// TS 用默认 `Array.sort()`(UTF-16 码元序),对 ASCII 键与 Rust 的 `str` 字节序一致;
/// 键里含非 ASCII 时两者语义可能不同,但酷狗接口的键全是 ASCII,这里保持字节序即可。
pub fn web_sign(params: &[(String, String)]) -> String {
    let mut joined_items: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    joined_items.sort();
    let joined: String = joined_items.concat();
    md5_hex(&format!("{SIGN_SALT}{joined}{SIGN_SALT}"))
}

// ============ 基础参数 ============

/// 当前 Unix 秒(TS `Math.floor(Date.now() / 1000)`)。
fn unix_secs() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .to_string()
}

/// TS `qrBaseParams()`:扫码两步的公共 query 基础参数
/// (听屿 `zl()`:dfid/uuid 固定,mid 即 uuid)。
///
/// mid 复用 `settings.kugouMid`(与搜索/歌单接口同一设备身份,见
/// [`super::importer::get_or_create_kugou_mid`])。
pub fn qr_base_params() -> Vec<(String, String)> {
    let mid = super::importer::get_or_create_kugou_mid();
    vec![
        ("dfid".to_string(), "-".to_string()),
        ("mid".to_string(), mid.clone()),
        ("uuid".to_string(), mid),
        ("clientver".to_string(), QR_CLIENTVER.to_string()),
        ("clienttime".to_string(), unix_secs()),
    ]
}

/// TS `signedGet`:补 signature → 拼 query → GET → JSON。
async fn signed_get(url: &str, params: Vec<(String, String)>) -> HttpResult<Value> {
    let mut all = params;
    all.push(("signature".to_string(), web_sign(&all)));
    // TS 用 encodeURIComponent(等价于本项目的 form_urlencode:未转义集一致)
    let qs: Vec<String> = all
        .iter()
        .map(|(k, v)| format!("{}={}", http::form_urlencode(k), http::form_urlencode(v)))
        .collect();
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(UA_KG));
    headers.insert(REFERER, HeaderValue::from_static("https://www.kugou.com/"));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/plain, */*"),
    );
    let full = format!("{url}?{}", qs.join("&"));
    // 酷狗登录接口超时 15s(与 TS AbortSignal.timeout(15_000) 一致);共用 client 是 15s 全局超时
    let resp = tokio::time::timeout(TIMEOUT, http::http_get_text(&full, &headers))
        .await
        .map_err(|_| HttpError("酷狗登录请求超时".to_string()))??;
    serde_json::from_str(&resp.text).map_err(|e| {
        HttpError(format!(
            "酷狗登录响应解析失败: {e}; body: {}",
            http::head(&resp.text, 200)
        ))
    })
}

// ============ 二维码生成 ============

/// 生成扫码登录二维码:返回 `(key, content)`(`content` 供手机酷狗扫码)。
///
/// 失败(网络/响应缺 key)返回 `Ok(None)`,与 TS `createKugouQr` 返回 `null` 对齐;
/// 只有 HTTP 层错误才冒泡(TS 侧 `signedGet` 抛错,`ipc` 捕获后返回 null)。
pub async fn create_kugou_qr(platform: &str) -> HttpResult<Option<(String, String)>> {
    let _ = platform; // 协议层无差异(见模块注释)
    let mut params = qr_base_params();
    params.push(("appid".to_string(), QR_CREATE_APPID.to_string()));
    params.push(("type".to_string(), "1".to_string()));
    params.push(("plat".to_string(), "4".to_string()));
    params.push((
        "qrcode_txt".to_string(),
        format!("{QR_TEXT_BASE}{QR_IDENTITY_APPID}&"),
    ));
    params.push(("srcappid".to_string(), SRC_APPID.to_string()));

    let json = signed_get(CREATE_HOST, params).await?;
    // TS 的降级链:data.qrcode → data.qrcode_key → data.key → root.qrcode → root.key
    // 每级都过 String(...) 再 trim;`??` 只对 null/undefined 回退,空串照用(后续 is_empty 判空)
    let data = json.get("data").cloned().unwrap_or(Value::Null);
    let pick = |v: Option<&Value>| -> String {
        match v {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            Some(other) => other.to_string().trim().to_string(),
        }
    };
    let key = [
        data.get("qrcode"),
        data.get("qrcode_key"),
        data.get("key"),
        json.get("qrcode"),
        json.get("key"),
    ]
    .into_iter()
    .map(pick)
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    if key.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        key.clone(),
        format!("{QR_TEXT_BASE}{QR_IDENTITY_APPID}&qrcode={key}"),
    )))
}

// ============ 轮询 ============

/// 轮询结果(TS `KugouQrStatus` 的 Rust 形态)。
///
/// `status` 取值与 TS 完全一致:`waiting` / `scanned` / `ok` / `expired` / `error`。
#[derive(Debug, Clone)]
pub struct KugouQrStatus {
    pub status: &'static str,
    pub message: String,
    /// 仅 `ok` 时有值。
    pub token: Option<String>,
    pub userid: Option<String>,
    pub vip_type: Option<String>,
    pub vip_token: Option<String>,
}

impl KugouQrStatus {
    fn simple(status: &'static str, message: &str) -> Self {
        Self {
            status,
            message: message.to_string(),
            token: None,
            userid: None,
            vip_type: None,
            vip_token: None,
        }
    }

    /// 序列化为 IPC 形状(commands 层直接转发 `{status,message}`;凭据部分单独处理)。
    pub fn to_json(&self) -> Value {
        json!({ "status": self.status, "message": self.message })
    }
}

/// 轮询扫码状态:`0` 过期 / `1` 等待扫码 / `2` 已扫待确认 / `4` 成功(带 token+userid)。
/// 成功后不需要任何设备注册或 token 换绑,凭据直接可用(云歌单协议见 `importer`)。
pub async fn poll_kugou_qr(platform: &str, key: &str) -> HttpResult<KugouQrStatus> {
    let _ = platform; // 协议层无差异
    let mut params = qr_base_params();
    params.push(("plat".to_string(), "4".to_string()));
    params.push(("appid".to_string(), QR_IDENTITY_APPID.to_string()));
    params.push(("srcappid".to_string(), SRC_APPID.to_string()));
    params.push(("qrcode".to_string(), key.to_string()));

    let json = signed_get(POLL_HOST, params).await?;
    let data = json.get("data").cloned().unwrap_or(Value::Null);
    // TS: Number(data.status ?? json.status ?? -1)(`??` 只对 null/undefined 回退)
    let status_num = data
        .get("status")
        .filter(|v| !v.is_null())
        .or_else(|| json.get("status").filter(|v| !v.is_null()))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .unwrap_or(-1);
    Ok(match status_num {
        2 => KugouQrStatus::simple("scanned", "已扫描,请在手机上确认"),
        0 => KugouQrStatus::simple("expired", "二维码已过期"),
        4 => {
            let token = data.get("token").and_then(Value::as_str).unwrap_or("").to_string();
            // TS: String(data.userid ?? data.user_id ?? data.KugooID ?? '')
            // `??` 只对 null/undefined 回退,**空字符串照用**(照抄 TS 语义)
            let userid = ["userid", "user_id", "KugooID"]
                .iter()
                .find_map(|k| data.get(*k).filter(|v| !v.is_null()))
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string().trim_matches('"').to_string())
                })
                .unwrap_or_default();
            if token.is_empty() || userid.is_empty() {
                KugouQrStatus::simple("error", "授权成功但未返回凭据")
            } else {
                let vip_type = data
                    .get("vip_type")
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string())
                    });
                let vip_token = data
                    .get("vip_token")
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string())
                    });
                KugouQrStatus {
                    status: "ok",
                    message: "登录成功".to_string(),
                    token: Some(token),
                    userid: Some(userid),
                    vip_type,
                    vip_token,
                }
            }
        }
        _ => KugouQrStatus::simple("waiting", "等待扫码..."),
    })
}

// ============ 凭据落库 ============

/// 把成功扫码得到的凭据写入 `library.json` 的 `kugouTokens[platform]`
/// (TS `setKugouTokenStore(platform, cred)`),并在凭据管理器里留一份镜像。
///
/// 说明:与 Electron 版不同,`library.json` 里**保留** token/userid 明文 ——
/// 现有 `importer`(云歌单/收藏)是直接从 `library.json` 读凭据的,任务约束不允许
/// 改动它的语义,所以这里只做"额外镜像进凭据管理器",不做槽位置空。
/// 将来 importer 改为读 `secrets` 后再切换成 Electron 那样的"只留结构"。
pub fn store_kugou_credentials(platform: &str, status: &KugouQrStatus) {
    let Some(token) = status.token.as_ref() else {
        return;
    };
    let userid = status.userid.clone().unwrap_or_default();
    let platform = if platform == "concept" { "concept" } else { "normal" };
    let mut cred = json!({ "token": token, "userid": userid });
    if let Some(vip_type) = status.vip_type.as_ref() {
        cred["vipType"] = json!(vip_type);
    }
    if let Some(vip_token) = status.vip_token.as_ref() {
        cred["vipToken"] = json!(vip_token);
    }
    // 设备 dfid 留空:扫码登录不需要注册设备,云歌单接口会用 settings.kugouMid 兜底
    let platform_owned = platform.to_string();
    let cred_for_store = cred.clone();
    crate::store::mutate(|root| {
        if let Some(tokens) = root
            .get_mut("kugouTokens")
            .and_then(Value::as_object_mut)
        {
            tokens.insert(platform_owned, cred_for_store);
        }
    });
    let tokens = crate::store::get_library()
        .get("kugouTokens")
        .cloned()
        .unwrap_or_else(|| json!({}));
    super::secrets::save_kugou_tokens(&tokens);
    // 资料卡(渲染层用 kugouProfile / kugouConceptProfile 判断登录态)
    let profile_key = if platform == "concept" {
        "kugouConceptProfile"
    } else {
        "kugouProfile"
    };
    let nickname = match status.vip_type.as_ref() {
        Some(_) => format!("酷狗用户 {userid}(VIP)"),
        None => format!("酷狗用户 {userid}"),
    };
    let uid = userid.parse::<i64>().unwrap_or(0);
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            obj.insert(
                profile_key.to_string(),
                json!({ "uid": uid, "nickname": nickname, "avatar": "" }),
            );
        }
    });
}

/// 登出:`kugouTokens[platform]` 删除 + 资料卡清空(TS `auth:kgLogout`)。
pub fn logout_kugou(platform: &str) {
    let platform = if platform == "concept" { "concept" } else { "normal" };
    let platform_owned = platform.to_string();
    let profile_key = if platform == "concept" {
        "kugouConceptProfile"
    } else {
        "kugouProfile"
    };
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            if let Some(tokens) = obj.get_mut("kugouTokens").and_then(Value::as_object_mut) {
                tokens.remove(&platform_owned);
            }
            obj.insert(profile_key.to_string(), Value::Null);
        }
    });
    let tokens = crate::store::get_library()
        .get("kugouTokens")
        .cloned()
        .unwrap_or_else(|| json!({}));
    super::secrets::save_kugou_tokens(&tokens);
}
