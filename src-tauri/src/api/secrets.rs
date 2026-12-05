//! 登录凭据加密存储(Electron `safeStorage` 的 Tauri 替代实现)。
//!
//! ## 与 Electron 的对应关系
//!
//! Electron 版 `src/main/store.ts` 落盘时用 `safeStorage.encryptString`(Windows 下即
//! DPAPI + 当前用户密钥)把 cookie/凭据加密成 `enc:<base64>` 写进 library.json 的
//! `biliCookieEnc` / `neteaseCookiesEnc` / `qqAuthEnc` / `kugouTokensEnc` 字段。
//!
//! Tauri 侧改为写 Windows 凭据管理器(CRED_TYPE_GENERIC,`keyring` crate),
//! 服务名固定 `BiliMusic`,条目名即下面的 key:
//!
//! | key                    | 内容(UTF-8 字符串)                        |
//! |------------------------|-------------------------------------------|
//! | `biliCookie`           | B 站 cookie 串(`a=1; b=2`)                |
//! | `neteaseCookies`       | 网易云 cookie map 的 JSON 串               |
//! | `qqAuth`               | QQ 凭据结构体 JSON 串                      |
//! | `kugouTokens`          | 酷狗 token map 的 JSON 串                  |
//! | `songRecognizeToken`   | AudD 识别 token(纯文本)                   |
//! | `kugouMid`             | 酷狗设备 mid(与登录态同源,一并托管)       |
//!
//! ## ⚠️ 从 Electron 版升级过来的用户(必读)
//!
//! Electron 写入的 `enc:` blob 是 **DPAPI 密文**,只有持有同一 Windows 用户密钥的进程
//! 才能解开。Rust 进程虽然通常也跑在同一用户下,但 DPAPI blob 的附加熵(entropy)由
//! Electron/Chromium 内部固定传入,格式无公开承诺 —— 解不开是常态,不能依赖。
//!
//! 因此 [`migrate_legacy_enc_fields`] 的策略是**不尝试解密、只做无损搬运**:
//! 把 library.json 里的 `biliCookieEnc`/`neteaseCookiesEnc`/`qqAuthEnc`/`kugouTokensEnc`
//! 原样(含 `enc:` 前缀)写入凭据管理器条目 `legacy:biliCookieEnc` 等,再从 library.json
//! 里删掉这四个字段(Tauri 侧本来也不会读它们)。
//! 用户的登录态**必须重新登录一次**(扫码/Cookie 粘贴),但原密文留在凭据管理器里,
//! 万一将来要做离线解密(拿到 Electron 侧的 entropy)不会丢东西。
//!
//! ## 失败语义(与 safeStorage 的回退行为对齐)
//!
//! `safeStorage.isEncryptionAvailable() === false` 时 Electron 回退为明文写 library.json。
//! 本模块同样:凭据管理器不可用(或被策略禁用)时 `set_secret` 返回 `false`,
//! 调用方自行决定是否回退到 library.json 明文字段(commands 层不落明文,只记日志)。

use keyring::Entry;
use serde_json::Value;

/// 凭据管理器里的服务名(与 Electron 版 userData 目录名一致,便于识别）。
pub const SERVICE: &str = "BiliMusic";

/// 关键条目名(其余名字走通用 [`set_secret`])。
pub const KEY_BILI_COOKIE: &str = "biliCookie";
pub const KEY_NETEASE_COOKIES: &str = "neteaseCookies";
pub const KEY_QQ_AUTH: &str = "qqAuth";
pub const KEY_KUGOU_TOKENS: &str = "kugouTokens";
pub const KEY_RECOGNIZE_TOKEN: &str = "songRecognizeToken";
pub const KEY_KUGOU_MID: &str = "kugouMid";

/// 迁移遗留 Electron DPAPI 密文时使用的条目前缀。
pub const LEGACY_PREFIX: &str = "legacy:";

/// library.json 里 Electron 时代的四个加密字段(名字与 `store.ts` 的 StoredSecrets 一致)。
pub const LEGACY_FIELDS: [&str; 4] = [
    "biliCookieEnc",
    "neteaseCookiesEnc",
    "qqAuthEnc",
    "kugouTokensEnc",
];

/// Electron 还加密过 `settings.songRecognizeToken`(`settings.songRecognizeTokenEnc`)。
/// 该字段在 settings 子对象里,迁移时一并归档,避免识别 token 在升级后悄悄丢失。
pub const LEGACY_SETTINGS_FIELD: &str = "songRecognizeTokenEnc";

/// 进程内串行化凭据管理器访问。
///
/// `keyring` crate 明确警告:Windows 凭据管理器对同一条目的并发写/读**不保证**按
/// 调用顺序生效(实测并发 set/get 会短暂读到旧值/空值)。登录流程虽然低频,
/// 但启动恢复与登出可能并发;这里用一把进程级锁把 set/get/delete 全部串起来。
fn keyring_guard() -> std::sync::MutexGuard<'static, ()> {
    use std::sync::{Mutex, OnceLock};
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// 打开一个凭据条目(条目不存在不算错误,由调用方按 None / false 处理)。
fn entry(key: &str) -> Result<Entry, keyring::Error> {
    Entry::new(SERVICE, key)
}

// ============ 底层读写(调用方必须已持 keyring_guard) ============

fn read_locked(key: &str) -> Option<String> {
    let e = entry(key).ok()?;
    match e.get_password() {
        Ok(v) if !v.is_empty() => Some(v),
        Ok(_) => None,
        Err(keyring::Error::NoEntry) => None,
        Err(err) => {
            eprintln!("[Secrets] get {key} failed: {err}");
            None
        }
    }
}

fn write_locked(key: &str, value: &str) -> bool {
    let Ok(e) = entry(key) else {
        eprintln!("[Secrets] keyring entry create failed for {key}");
        return false;
    };
    match e.set_password(value) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("[Secrets] set {key} failed: {err}");
            false
        }
    }
}

fn delete_locked(key: &str) -> bool {
    let Ok(e) = entry(key) else { return false };
    match e.delete_credential() {
        Ok(()) => true,
        Err(keyring::Error::NoEntry) => true,
        Err(err) => {
            eprintln!("[Secrets] delete {key} failed: {err}");
            false
        }
    }
}

// ============ 公共 API(自动加锁) ============

/// 写入/覆盖一个凭据。成功返回 `true`。
///
/// 空字符串视为"删除"(避免凭据管理器里留下空条目占位)。
///
/// 写入后立刻读回校验一次(不匹配则重写),让 `true` 真正代表"已持久化"
/// —— Windows 凭据管理器偶尔会在写入后短暂读到旧值。
pub fn set_secret(key: &str, value: &str) -> bool {
    let _guard = keyring_guard();
    if value.is_empty() {
        return delete_locked(key);
    }
    for _attempt in 0..2 {
        if write_locked(key, value) && read_locked(key).as_deref() == Some(value) {
            return true;
        }
        eprintln!("[Secrets] set {key} 未立即读回,重试写入");
    }
    false
}

/// 读取一个凭据。不存在 / 不可读 → `None`。
pub fn get_secret(key: &str) -> Option<String> {
    let _guard = keyring_guard();
    read_locked(key)
}

/// 删除一个凭据。条目本来不存在也算成功。
pub fn delete_secret(key: &str) -> bool {
    let _guard = keyring_guard();
    delete_locked(key)
}

/// 凭据管理器是否可用(探测式:写入一个临时探测条目再删除)。
///
/// 结果会缓存 —— 凭据管理器可用性在一次进程生命周期内不会变化,
/// 而且每次探测都会在 Windows 事件日志里留下一条记录。
pub fn is_available() -> bool {
    use std::sync::OnceLock;
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        const PROBE: &str = "__probe__";
        let ok = set_secret(PROBE, "1") && get_secret(PROBE).as_deref() == Some("1");
        delete_secret(PROBE);
        if !ok {
            eprintln!(
                "[Secrets] 系统凭据管理器不可用:登录态将无法加密保存(重新登录后需每次重登)"
            );
        }
        ok
    })
}

// ============ 迁移:Electron DPAPI 密文无损搬运 ============

/// 迁移结果(供启动日志/诊断命令使用)。
#[derive(Debug, Default, Clone)]
pub struct LegacyMigration {
    /// 已经搬到 `legacy:*` 条目里的字段名(原 library.json 键名)。
    pub moved: Vec<String>,
    /// 因为凭据管理器不可用而没能搬走、仍留在 library.json 里的字段名。
    pub kept_in_file: Vec<String>,
}

impl LegacyMigration {
    pub fn is_empty(&self) -> bool {
        self.moved.is_empty() && self.kept_in_file.is_empty()
    }

    /// 给日志用的单行摘要。
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.moved.is_empty() {
            parts.push(format!(
                "已把 {} 的 Electron DPAPI 密文归档进凭据管理器(条目 legacy:*)",
                self.moved.join(", ")
            ));
        }
        if !self.kept_in_file.is_empty() {
            parts.push(format!(
                "{} 因凭据管理器不可用仍留在 library.json",
                self.kept_in_file.join(", ")
            ));
        }
        parts.join(";")
    }
}

/// 扫描 library.json 顶层的 Electron 加密字段,把原始 `enc:...` 串搬进凭据管理器。
///
/// 行为:
/// 1. 仅当字段值是以 `enc:` 开头的非空字符串时才算遗留密文;
/// 2. 写入 `legacy:<字段名>` 条目(值原样,不解析、不解密);
/// 3. 写入成功后从 library.json 删除该字段并落盘;
/// 4. 凭据管理器不可用时**保留字段不动**,返回 `kept_in_file`,避免丢数据。
///
/// 该函数幂等:重复调用不会重复搬运已删除的字段。
///
/// 注意:这里只做搬运,不做解密。DPAPI 密文在没有 Electron 侧 entropy 的情况下
/// 无法解开,所以**老用户的登录态一律需要重新登录一次**(扫码/Cookie 粘贴)。
pub fn migrate_legacy_enc_fields() -> LegacyMigration {
    let mut report = LegacyMigration::default();
    let library = crate::store::get_library();
    let Some(root) = library.as_object() else {
        return report;
    };
    // 先做一次快照,避免在 mutate 闭包里借用冲突
    let mut present: Vec<(String, String)> = LEGACY_FIELDS
        .iter()
        .filter_map(|field| {
            let value = root.get(*field)?.as_str()?;
            if value.starts_with("enc:") && value.len() > "enc:".len() {
                Some(((*field).to_string(), value.to_string()))
            } else {
                None
            }
        })
        .collect();
    // settings.songRecognizeTokenEnc 也在 Electron 的加密字段里
    let settings_blob = root
        .get("settings")
        .and_then(Value::as_object)
        .and_then(|s| s.get(LEGACY_SETTINGS_FIELD))
        .and_then(Value::as_str)
        .filter(|v| v.starts_with("enc:") && v.len() > "enc:".len())
        .map(|v| (LEGACY_SETTINGS_FIELD.to_string(), v.to_string()));
    if let Some(entry) = settings_blob {
        present.push(entry);
    }
    if present.is_empty() {
        return report;
    }
    if !is_available() {
        report.kept_in_file = present.into_iter().map(|(f, _)| f).collect();
        return report;
    }
    let mut moved_fields: Vec<String> = Vec::new();
    for (field, blob) in &present {
        let legacy_key = format!("{LEGACY_PREFIX}{field}");
        if set_secret(&legacy_key, blob) {
            moved_fields.push(field.clone());
        } else {
            report.kept_in_file.push(field.clone());
        }
    }
    if !moved_fields.is_empty() {
        let moved_set: Vec<String> = moved_fields.clone();
        crate::store::mutate(|root| {
            if let Some(obj) = root.as_object_mut() {
                for field in &moved_set {
                    if field == LEGACY_SETTINGS_FIELD {
                        if let Some(settings) = obj.get_mut("settings").and_then(Value::as_object_mut)
                        {
                            settings.remove(field);
                        }
                    } else {
                        obj.remove(field);
                    }
                }
            }
        });
        crate::store::save_now();
    }
    report.moved = moved_fields;
    if !report.is_empty() {
        eprintln!(
            "[Secrets] 检测到 Electron 旧版加密凭据:{}。\
             DPAPI 密文无法在 Tauri 进程内解密,**请重新登录各平台**(扫码或粘贴 Cookie)。",
            report.summary()
        );
    }
    report
}

// ============ 便捷封装:四个平台的凭据读写 ============

/// 保存 B 站 cookie(空串 = 登出)。返回是否成功**加密**托管进凭据管理器
/// (`false` 表示凭据管理器不可用,调用方需回退到 library.json 明文)。
pub fn save_bili_cookie(cookie: &str) -> bool {
    if cookie.is_empty() {
        delete_secret(KEY_BILI_COOKIE);
        return true;
    }
    set_secret(KEY_BILI_COOKIE, cookie)
}

pub fn load_bili_cookie() -> Option<String> {
    get_secret(KEY_BILI_COOKIE)
}

/// 保存网易云 cookie map(JSON 串);空 map 视为登出。
pub fn save_netease_cookies(cookies: &std::collections::HashMap<String, String>) {
    if cookies.is_empty() {
        delete_secret(KEY_NETEASE_COOKIES);
        return;
    }
    if let Ok(text) = serde_json::to_string(cookies) {
        set_secret(KEY_NETEASE_COOKIES, &text);
    }
}

pub fn load_netease_cookies() -> std::collections::HashMap<String, String> {
    get_secret(KEY_NETEASE_COOKIES)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// 保存 QQ 凭据结构体 JSON。
pub fn save_qq_auth(auth: &serde_json::Value) {
    let empty = auth
        .get("cookie")
        .and_then(|v| v.as_str())
        .map(str::is_empty)
        .unwrap_or(true);
    if empty {
        delete_secret(KEY_QQ_AUTH);
        return;
    }
    if let Ok(text) = serde_json::to_string(auth) {
        set_secret(KEY_QQ_AUTH, &text);
    }
}

pub fn load_qq_auth() -> Option<serde_json::Value> {
    get_secret(KEY_QQ_AUTH).and_then(|text| serde_json::from_str(&text).ok())
}

/// 保存酷狗 token map(JSON 串);空 map 视为登出。
pub fn save_kugou_tokens(tokens: &serde_json::Value) {
    let empty = tokens.as_object().map(|m| m.is_empty()).unwrap_or(true);
    if empty {
        delete_secret(KEY_KUGOU_TOKENS);
        return;
    }
    if let Ok(text) = serde_json::to_string(tokens) {
        set_secret(KEY_KUGOU_TOKENS, &text);
    }
}

pub fn load_kugou_tokens() -> serde_json::Value {
    get_secret(KEY_KUGOU_TOKENS)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_when_available() {
        if !is_available() {
            eprintln!("skip: keyring unavailable");
            return;
        }
        let key = "test:roundtrip";
        assert!(set_secret(key, "hello-世界"));
        assert_eq!(get_secret(key).as_deref(), Some("hello-世界"));
        assert!(set_secret(key, "overwritten"));
        assert_eq!(get_secret(key).as_deref(), Some("overwritten"));
        assert!(delete_secret(key));
        assert_eq!(get_secret(key), None);
    }
}
