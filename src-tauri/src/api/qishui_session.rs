//! 汽水音乐会话语义(对齐 Electron `src/main/api/qishui.ts` 的 `createSessionStore`)。
//!
//! 凭据落 `library.json`(与其它平台凭据同级):
//! - `qishuiSession`:JSON 字符串(TS 用 `JSON.stringify(current)` 存字符串,不是对象)
//! - `qishuiDeviceId`:19 位十进制设备指纹
//!
//! 惰性 deviceId:模块加载可能早于 `store::init()`,此时落盘会静默丢失 → 每次读写都从
//! `library.json` 现取;存档里没有时依次尝试「当前会话自带的 deviceId」→「新生成」,
//! 新生成后立刻写回。这与 TS 的 `get deviceId()` 完全一致,重启不会掉登录。

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use super::qishui::{
    create_qishui_device_id, is_qishui_device_id, QishuiSession, QishuiSessionStore,
};

/// `library.json` 里的会话键(`SESSION_KEY`)。
pub const SESSION_KEY: &str = "qishuiSession";
/// `library.json` 里的设备指纹键(`DEVICE_KEY`)。
pub const DEVICE_KEY: &str = "qishuiDeviceId";

/// 读 `library.json` 原始字段(对象根)。
fn read_root() -> Value {
    crate::store::get_library()
}

fn read_field(key: &str) -> Option<Value> {
    read_root().get(key).cloned()
}

fn write_field(key: &str, value: Value) {
    let key = key.to_string();
    crate::store::mutate(move |root| {
        if let Value::Object(map) = root {
            map.insert(key.clone(), value.clone());
        }
    });
}

fn delete_field(key: &str) {
    let key = key.to_string();
    crate::store::mutate(move |root| {
        if let Value::Object(map) = root {
            map.remove(&key);
        }
    });
}

/// 解析存档会话:TS 存的是 JSON 字符串;兼容直接存对象的旧/新形态。
pub fn parse_session(raw: &Value) -> Option<QishuiSession> {
    match raw {
        Value::String(text) => serde_json::from_str::<QishuiSession>(text).ok(),
        Value::Object(_) => serde_json::from_value::<QishuiSession>(raw.clone()).ok(),
        _ => None,
    }
}

/// 从 `library.json` 读会话(不缓存)。
pub fn load_session() -> Option<QishuiSession> {
    read_field(SESSION_KEY).and_then(|raw| parse_session(&raw))
}

/// 从 `library.json` 读设备指纹(仅当符合 `^\d{19}$`)。
pub fn load_device_id() -> Option<String> {
    match read_field(DEVICE_KEY) {
        Some(Value::String(s)) if is_qishui_device_id(&s) => Some(s),
        _ => None,
    }
}

/// TS `sessions.get deviceId`:存档 → 会话自带 → 新生成(并立刻写回)。
pub fn device_id() -> String {
    if let Some(saved) = load_device_id() {
        return saved;
    }
    let recovered = load_session()
        .map(|s| s.device_id)
        .filter(|id| is_qishui_device_id(id));
    let fresh = recovered.unwrap_or_else(create_qishui_device_id);
    write_field(DEVICE_KEY, json!(fresh));
    fresh
}

/// 写会话(TS `set(session)`):`version: 1`,同时把会话自带的 deviceId 固化。
pub fn save_session(session: &QishuiSession) {
    let mut stored = session.clone();
    stored.version = 1;
    let text = serde_json::to_string(&stored).unwrap_or_else(|_| "null".to_string());
    // 两步写入合并为一次 mutate,避免中间态落盘
    let device = if is_qishui_device_id(&session.device_id) {
        Some(session.device_id.clone())
    } else {
        None
    };
    crate::store::mutate(move |root| {
        if let Value::Object(map) = root {
            map.insert(SESSION_KEY.to_string(), Value::String(text));
            if let Some(device) = device {
                map.insert(DEVICE_KEY.to_string(), Value::String(device));
            }
        }
    });
}

/// 清空会话(TS `clear()`):只删 `qishuiSession`,保留 deviceId。
pub fn clear_session() {
    delete_field(SESSION_KEY);
}

// ============================ 全局会话库(供 api::qishui::global_api) ============================

/// `library.json` 支撑的会话库;`revision` 随每次 set/clear 递增(账号切换检测)。
pub struct LibrarySessions {
    revision: Mutex<u64>,
}

impl LibrarySessions {
    fn bump(&self) -> u64 {
        let mut rev = self.revision.lock().unwrap_or_else(|e| e.into_inner());
        *rev += 1;
        *rev
    }
}

impl QishuiSessionStore for LibrarySessions {
    fn device_id(&self) -> String {
        device_id()
    }

    fn revision(&self) -> u64 {
        *self.revision.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self) -> Option<QishuiSession> {
        load_session()
    }

    fn set(&self, session: &QishuiSession) {
        save_session(session);
        self.bump();
    }

    fn clear(&self) {
        clear_session();
        self.bump();
    }
}

static SESSIONS: OnceLock<std::sync::Arc<dyn QishuiSessionStore>> = OnceLock::new();

/// 进程级会话库单例(`revision` 在进程内共享,账号切换检测依赖它)。
pub fn library_sessions() -> std::sync::Arc<dyn QishuiSessionStore> {
    SESSIONS
        .get_or_init(|| {
            std::sync::Arc::new(LibrarySessions {
                revision: Mutex::new(0),
            })
        })
        .clone()
}
