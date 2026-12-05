//! 听歌识别(识曲):WAV → AudD → 歌曲信息。
//!
//! 对应 Electron 版 `src/main/api/recognize.ts`:
//! - 同一 AudD 接口 `https://api.audd.io/`,multipart/form-data:
//!   `api_token` / `audio`(clip.wav)/ `return=apple_music,spotify`;
//! - 同一套中文错误文案(未配置 token / HTTP 失败 / AudD 返回 error / 没识别出歌曲);
//! - 返回 `{ title, artist, album?, provider: "audd" }`。
//!
//! Token 存储从 Electron 的 `settings.songRecognizeToken`(DPAPI 加密落盘)改为
//! Windows 凭据管理器(见 `api::secrets::KEY_RECOGNIZE_TOKEN`)。读取时兼容旧版本
//! 遗留在 settings 里的明文 token,并顺手迁入凭据管理器。

use serde_json::Value;

use crate::api::secrets::{self, KEY_RECOGNIZE_TOKEN};

/// AudD 未配置 token 时的提示(Electron 原文)。
pub const NO_TOKEN_MSG: &str =
    "未配置识别服务:请到「设置 → 听歌识别」填入 AudD API Token(audd.io 免费注册)";
/// 未识别出歌曲时的提示(Electron 原文)。
pub const NO_MATCH_MSG: &str = "没有识别出歌曲:确保正在播放音乐且音量足够,再试一次";

/// 读取 AudD token:凭据管理器优先;兼容旧版明文 `settings.songRecognizeToken`。
pub fn get_token() -> String {
    if let Some(t) = secrets::get_secret(KEY_RECOGNIZE_TOKEN) {
        if !t.trim().is_empty() {
            return t;
        }
    }
    // 旧版(或 Electron 迁移未加密)遗留在 settings 里的明文 token
    let legacy = crate::store::get_settings()
        .get("songRecognizeToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(t) = legacy {
        // 迁入凭据管理器,成功后从 settings 抹掉明文
        if secrets::set_secret(KEY_RECOGNIZE_TOKEN, &t) {
            crate::store::mutate(|root| {
                if let Some(settings) = root.get_mut("settings").and_then(Value::as_object_mut) {
                    settings.remove("songRecognizeToken");
                }
            });
            crate::store::schedule_save();
        }
        return t;
    }
    String::new()
}

/// 保存/清空 AudD token(空串 = 清空)。返回是否成功写入凭据管理器。
pub fn set_token(token: &str) -> bool {
    let token = token.trim();
    let ok = if token.is_empty() {
        secrets::delete_secret(KEY_RECOGNIZE_TOKEN)
    } else {
        let ok = secrets::set_secret(KEY_RECOGNIZE_TOKEN, token);
        if !ok {
            eprintln!(
                "[Recognize] 凭据管理器不可用,AudD token 未能持久化(重启后需重新填写)"
            );
        }
        ok
    };
    // 清理可能残留的旧明文字段(避免两份来源不一致)。
    // 仅在「凭据管理器写入成功」或「本次就是清空」时抹掉:否则 keyring 不可用时
    // 删掉明文会直接把用户的 token 弄丢。
    if ok || token.is_empty() {
        crate::store::mutate(|root| {
            if let Some(settings) = root.get_mut("settings").and_then(Value::as_object_mut) {
                if settings.contains_key("songRecognizeToken") {
                    settings.remove("songRecognizeToken");
                }
            }
        });
    }
    ok
}

/// 把 WAV 字节 POST 给 AudD,解析 `result` 为 `{title, artist, album, provider}`。
pub async fn recognize_wav(wav: &[u8]) -> Result<Value, String> {
    let token = get_token();
    if token.trim().is_empty() {
        return Err(NO_TOKEN_MSG.to_string());
    }

    let part = reqwest::multipart::Part::bytes(wav.to_vec())
        .file_name("clip.wav")
        .mime_str("audio/wav")
        .map_err(|e| format!("构造上传请求失败: {e}"))?;
    // 与 Electron recognize.ts 严格一致:字段名 `audio`,return=timecode
    let form = reqwest::multipart::Form::new()
        .text("api_token", token)
        .part("audio", part)
        .text("return", "timecode");

    let resp = crate::api::http::client()
        .post("https://api.audd.io/")
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("识别服务请求失败: {e}"))?;

    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Err(format!("识别服务 HTTP {status}"));
    }
    let j: Value = resp
        .json()
        .await
        .map_err(|e| format!("识别服务返回了无法解析的响应: {e}"))?;

    if let Some(err) = j.get("error").filter(|v| !v.is_null()) {
        let code = err.get("error_code").map(value_text).unwrap_or_default();
        let msg = err
            .get("error_message")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("识别失败({code}): {msg}"));
    }

    let r = j.get("result").filter(|v| !v.is_null());
    let title = r
        .and_then(|r| r.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        return Err(NO_MATCH_MSG.to_string());
    }
    let artist = r
        .and_then(|r| r.get("artist"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let album = r
        .and_then(|r| r.get("album"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    let mut out = serde_json::json!({
        "title": title,
        "artist": artist,
        "provider": "audd",
    });
    if let Some(album) = album {
        out["album"] = Value::String(album.to_string());
    }
    Ok(out)
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}
