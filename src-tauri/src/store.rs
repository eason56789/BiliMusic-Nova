//! 曲库持久化(library.json,对应 Electron `src/main/store.ts`)。
//!
//! 设计要点(与 TS 行为一致):
//! - 数据目录 = app_data_dir(Windows: %APPDATA%/BiliMusic),复用既有 library.json
//! - 原子写:先写 `.tmp` 再 rename,避免崩溃留下半截文件
//! - 防抖落盘:高频 setSetting 合并写入,退出时强制 flush
//! - 设置白名单 + 类型校验(对齐 TS setSetting)
//!
//! 默认设置以 `store/defaults.json` 内嵌(102 键,由 store.ts defaultSettings 提取),
//! 保证与 Electron 版逐键一致。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value};

/// 默认设置(内嵌 JSON,102 键)。
const DEFAULTS_JSON: &str = include_str!("store/defaults.json");

pub fn default_settings() -> Value {
    serde_json::from_str(DEFAULTS_JSON).unwrap_or_else(|_| Value::Object(Map::new()))
}

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static STORE: OnceLock<Mutex<Value>> = OnceLock::new();

fn store() -> &'static Mutex<Value> {
    STORE.get_or_init(|| Mutex::new(empty_data()))
}

pub fn empty_data() -> Value {
    json!({
        "songs": {},
        "playlists": [],
        "recentPlays": [],
        "searchHistory": [],
        "downloads": [],
        "downloadedIds": [],
        "settings": default_settings(),
        "biliCookie": "",
        "neteaseCookies": {},
        "qqAuth": { "cookie": "", "musicid": "", "musickey": "", "refreshKey": "" },
        "kugouTokens": {},
        "biliProfile": null,
        "neteaseProfile": null,
        "qqProfile": null,
        "kugouProfile": null,
        "qishuiProfile": null,
        "kugouConceptProfile": null,
        "listenStats": { "totalMs": 0, "todayMs": 0, "date": "" },
        "favoriteIds": [],
        "lyricOffsets": {},
        "resumePlayback": null
    })
}

pub fn library_path() -> Option<PathBuf> {
    DATA_DIR.get().map(|d| d.join("library.json"))
}

/// 启动加载:读 library.json 并与默认结构合并(未知字段保留、缺失字段补默认)。
pub fn init(app_data_dir: PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(&app_data_dir)?;
    let path = app_data_dir.join("library.json");
    let mut merged = empty_data();
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&text) {
            if let Value::Object(dst) = &mut merged {
                for (k, v) in raw {
                    if k == "settings" {
                        if let (Some(Value::Object(d)), Value::Object(s)) = (dst.get(&k), &v) {
                            let mut ms = d.clone();
                            for (sk, sv) in s {
                                ms.insert(sk.clone(), sv.clone());
                            }
                            dst.insert(k, Value::Object(ms));
                            continue;
                        }
                    }
                    dst.insert(k, v);
                }
            }
        }
    }
    migrate_recent_plays(&mut merged);
    let _ = DATA_DIR.set(app_data_dir);
    *store().lock().unwrap_or_else(|e| e.into_inner()) = merged;
    Ok(())
}

/// 迁移:`recentPlays` 曾被写成裸 id 字符串数组(与 TS RecentPlay 形状不符),
/// 这里转成 `{ song, playedAt }`;无法解析的条目直接丢弃。
fn migrate_recent_plays(root: &mut Value) {
    let songs = root.get("songs").cloned().unwrap_or_else(|| json!({}));
    let Some(arr) = root
        .get_mut("recentPlays")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let mut out: Vec<Value> = Vec::with_capacity(arr.len());
    let now = now_ms();
    for item in arr.iter() {
        match item {
            // 正确形状:保留
            Value::Object(o) if o.get("song").is_some() => out.push(item.clone()),
            // 裸 id:从 songs 表还原
            Value::String(id) => {
                if let Some(song) = songs.get(id.as_str()) {
                    out.push(json!({ "song": song.clone(), "playedAt": now }));
                }
            }
            _ => {}
        }
    }
    *arr = out;
}

pub fn get_library() -> Value {
    store().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn get_settings() -> Value {
    let s = store().lock().unwrap_or_else(|e| e.into_inner());
    s.get("settings").cloned().unwrap_or_else(default_settings)
}

/// 原子落盘。
pub fn save_now() {
    let Some(path) = library_path() else { return };
    let snapshot = store().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let tmp = path.with_extension("json.tmp");
    if let Ok(text) = serde_json::to_string(&snapshot) {
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// 防抖落盘:300ms 内的连续变更合并(以首次为起点)。
static SAVE_WINDOW: OnceLock<Mutex<Option<std::time::Instant>>> = OnceLock::new();

pub fn schedule_save() {
    let cell = SAVE_WINDOW.get_or_init(|| Mutex::new(None));
    let now = std::time::Instant::now();
    let due = {
        let mut w = cell.lock().unwrap_or_else(|e| e.into_inner());
        match *w {
            Some(t) => {
                if now.duration_since(t).as_millis() >= 300 {
                    *w = Some(now);
                    true
                } else {
                    false
                }
            }
            None => {
                *w = Some(now);
                true
            }
        }
    };
    if due {
        save_now();
    }
}

/// 设置白名单校验 + 写入(对齐 TS setSetting:未知键/类型不符原样返回)。
pub fn set_setting(key: &str, value: &Value) -> Value {
    let def = default_settings();
    let Some(defv) = def.get(key) else {
        return get_settings();
    };
    let type_ok = matches!(
        (defv, value),
        (Value::String(_), Value::String(_))
            | (Value::Bool(_), Value::Bool(_))
            | (Value::Number(_), Value::Number(_))
            | (Value::Array(_), Value::Array(_))
            | (Value::Object(_), Value::Object(_))
    );
    if !type_ok || value.is_null() {
        return get_settings();
    }
    {
        let mut s = store().lock().unwrap_or_else(|e| e.into_inner());
        if let Value::Object(root) = &mut *s {
            if let Some(Value::Object(settings)) = root.get_mut("settings") {
                settings.insert(key.to_string(), value.clone());
            }
        }
    }
    schedule_save();
    get_settings()
}

/// 分区恢复默认(空/缺省 = 全量恢复;保留 onboarded)。
pub fn reset_settings(sections: Option<Vec<String>>) -> Value {
    let mut next = default_settings();
    if let Some(secs) = sections.filter(|s| !s.is_empty()) {
        let cur = get_settings();
        if let Value::Object(nm) = &mut next {
            if let Value::Object(cm) = &cur {
                for (k, v) in cm {
                    if !secs.iter().any(|sec| section_covers(sec, k)) {
                        nm.insert(k.clone(), v.clone());
                    }
                }
            }
            nm.insert("onboarded".to_string(), Value::Bool(true));
        }
    } else if let Value::Object(nm) = &mut next {
        nm.insert("onboarded".to_string(), Value::Bool(true));
    }
    {
        let mut s = store().lock().unwrap_or_else(|e| e.into_inner());
        if let Value::Object(root) = &mut *s {
            root.insert("settings".to_string(), next.clone());
        }
    }
    save_now();
    next
}

fn section_covers(section: &str, key: &str) -> bool {
    match section {
        "appearance" => matches!(
            key,
            "theme"
                | "accent"
                | "pageAnimation"
                | "motionLevel"
                | "motionSpeed"
                | "motionFine"
                | "motionHifi"
                | "playerBarStyle"
                | "uiScale"
                | "density"
                | "uiModules"
                | "latentBackground"
                | "customBgImage"
                | "customBgEnabled"
                | "customBgDim"
                | "customBgBlur"
                | "uiBgImage"
                | "uiBgEnabled"
                | "uiBgDim"
                | "uiBgBlur"
                | "windowEffect"
                | "glassAlpha"
                | "customCss"
        ),
        "playback" => matches!(
            key,
            "playbackRate"
                | "pitchSemitones"
                | "preservePitch"
                | "volume"
                | "eqEnabled"
                | "eqGains"
                | "sleepTimerMinutes"
                | "sleepFadeOut"
                | "neteaseFallback"
        ),
        "lyrics" => key.starts_with("lyric") || key.starts_with("pv"),
        "float" => key.starts_with("float"),
        _ => false,
    }
}

pub fn mutate<F: FnOnce(&mut Value)>(f: F) {
    {
        let mut s = store().lock().unwrap_or_else(|e| e.into_inner());
        f(&mut s);
    }
    schedule_save();
}

fn push_front_unique(arr: &mut Vec<Value>, value: Value, cap: usize) {
    arr.retain(|v| v != &value);
    arr.insert(0, value);
    if arr.len() > cap {
        arr.truncate(cap);
    }
}

/// 把一次播放插入最近播放数组:同名去重、最新置顶、**不截断**。
///
/// 纯函数(不碰全局 store),便于对拍/回归测试。
fn push_recent(recent: &mut Vec<Value>, song: &Value, played_at: i64) {
    let id = song.get("id").and_then(Value::as_str);
    recent.retain(|r| {
        r.get("song")
            .and_then(|x| x.get("id"))
            .and_then(Value::as_str)
            != id
    });
    recent.insert(0, json!({ "song": song, "playedAt": played_at }));
}

/// 最近播放(去重前置,**不设条数上限**)。
///
/// 原先这里(以及 Electron 原版的 `store.ts`)会 `.slice(0, 200)`,
/// 导致「最近播放」永远只显示 200 首。用户反馈后去掉上限:历史记录按时间
/// 一直累积,由用户自己通过「清空最近播放」管理。
pub fn add_recent(song: &Value) {
    let Some(id) = song.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    let song = song.clone();
    mutate(|s| {
        if let Some(Value::Object(songs)) = s.get_mut("songs") {
            songs.insert(id.clone(), song.clone());
        }
        // 形状必须是 { song, playedAt }(shared/types.ts RecentPlay),
        // 渲染层按 r.song 取数据;存裸 id 会让列表出现 undefined 并整页崩溃
        if let Some(Value::Array(recent)) = s.get_mut("recentPlays") {
            push_recent(recent, &song, now_ms());
        }
    });
}

/// 收藏切换,返回切换后的收藏态。
pub fn toggle_favorite(song: &Value) -> bool {
    let Some(id) = song.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return false;
    };
    let mut now_fav = false;
    mutate(|s| {
        if let Some(Value::Object(songs)) = s.get_mut("songs") {
            songs.insert(id.clone(), song.clone());
        }
        if let Some(Value::Array(favs)) = s.get_mut("favoriteIds") {
            if let Some(pos) = favs.iter().position(|v| v.as_str() == Some(id.as_str())) {
                favs.remove(pos);
            } else {
                favs.insert(0, Value::String(id.clone()));
                now_fav = true;
            }
        }
    });
    now_fav
}

pub fn get_favorites() -> Value {
    let s = store().lock().unwrap_or_else(|e| e.into_inner());
    let ids = s
        .get("favoriteIds")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let songs = s.get("songs").cloned().unwrap_or_else(|| json!({}));
    Value::Array(
        ids.iter()
            .filter_map(|id| id.as_str())
            .filter_map(|id| songs.get(id).cloned())
            .collect(),
    )
}

pub fn add_search_history(q: &str) {
    let q = q.trim();
    if q.is_empty() {
        return;
    }
    let q = q.to_string();
    mutate(|s| {
        if let Some(Value::Array(hist)) = s.get_mut("searchHistory") {
            push_front_unique(hist, Value::String(q), 30);
        }
    });
}

pub fn remove_search_history(q: &str) {
    let q = q.to_string();
    mutate(|s| {
        if let Some(Value::Array(hist)) = s.get_mut("searchHistory") {
            hist.retain(|v| v.as_str() != Some(q.as_str()));
        }
    });
}

pub fn clear_search_history() {
    mutate(|s| {
        if let Value::Object(root) = s {
            root.insert("searchHistory".to_string(), json!([]));
        }
    });
}

pub fn add_song(song: &Value) {
    let Some(id) = song.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    mutate(|s| {
        if let Some(Value::Object(songs)) = s.get_mut("songs") {
            songs.insert(id, song.clone());
        }
    });
}

pub fn create_playlist(name: &str, description: Option<&str>) -> Value {
    let now = now_ms();
    let id = format!("pl-{now}");
    let playlist = json!({
        "id": id,
        "name": name,
        "description": description.unwrap_or(""),
        "songIds": [],
        "coverUrl": null,
        "createdAt": now,
        "updatedAt": now
    });
    let pl = playlist.clone();
    mutate(|s| {
        if let Some(Value::Array(list)) = s.get_mut("playlists") {
            list.push(playlist);
        }
    });
    pl
}

pub fn delete_playlist(id: &str) {
    let id = id.to_string();
    mutate(|s| {
        if let Some(Value::Array(list)) = s.get_mut("playlists") {
            list.retain(|p| p.get("id").and_then(Value::as_str) != Some(id.as_str()));
        }
    });
}

pub fn update_playlist(playlist: &Value) {
    let Some(id) = playlist.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    let patch = playlist.clone();
    mutate(|s| {
        if let Some(Value::Array(list)) = s.get_mut("playlists") {
            if let Some(slot) = list
                .iter_mut()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(id.as_str()))
            {
                *slot = patch;
            }
        }
    });
}

fn playlists_snapshot() -> Value {
    store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get("playlists")
        .cloned()
        .unwrap_or_else(|| json!([]))
}

pub fn add_to_playlist(playlist_id: &str, songs: &[Value]) -> Value {
    let pid = playlist_id.to_string();
    let ids: Vec<String> = songs
        .iter()
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let song_map: HashMap<String, Value> = songs
        .iter()
        .filter_map(|s| {
            s.get("id")
                .and_then(Value::as_str)
                .map(|id| (id.to_string(), s.clone()))
        })
        .collect();
    mutate(|s| {
        if let Some(Value::Object(sm)) = s.get_mut("songs") {
            for (id, song) in &song_map {
                sm.insert(id.clone(), song.clone());
            }
        }
        if let Some(Value::Array(list)) = s.get_mut("playlists") {
            if let Some(pl) = list
                .iter_mut()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(pid.as_str()))
            {
                if let Some(Value::Array(ids_arr)) = pl.get_mut("songIds") {
                    for id in &ids {
                        if !ids_arr.iter().any(|v| v.as_str() == Some(id.as_str())) {
                            ids_arr.push(Value::String(id.clone()));
                        }
                    }
                }
                pl["updatedAt"] = json!(now_ms());
            }
        }
    });
    playlists_snapshot()
}

pub fn remove_from_playlist(playlist_id: &str, song_id: &str) -> Value {
    let (pid, sid) = (playlist_id.to_string(), song_id.to_string());
    mutate(|s| {
        if let Some(Value::Array(list)) = s.get_mut("playlists") {
            if let Some(pl) = list
                .iter_mut()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(pid.as_str()))
            {
                if let Some(Value::Array(ids)) = pl.get_mut("songIds") {
                    ids.retain(|v| v.as_str() != Some(sid.as_str()));
                }
                pl["updatedAt"] = json!(now_ms());
            }
        }
    });
    playlists_snapshot()
}

pub fn clear_recent() {
    mutate(|s| {
        if let Value::Object(root) = s {
            root.insert("recentPlays".to_string(), json!([]));
        }
    });
}

/// 听歌时长(单次上限 1 分钟;跨天分桶)。
pub fn add_listen_time(ms: f64) {
    let ms = ms.clamp(0.0, 60_000.0);
    let today = local_today();
    mutate(|s| {
        if let Some(stats) = s.get_mut("listenStats") {
            if stats.get("date").and_then(Value::as_str) != Some(today.as_str()) {
                stats["todayMs"] = json!(0);
                stats["date"] = json!(today);
            }
            let total = stats.get("totalMs").and_then(Value::as_f64).unwrap_or(0.0);
            let today_ms = stats.get("todayMs").and_then(Value::as_f64).unwrap_or(0.0);
            stats["totalMs"] = json!(total + ms);
            stats["todayMs"] = json!(today_ms + ms);
        }
    });
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 本地日期 YYYY-MM-DD(无 chrono:UTC 天数换日期,Windows 时区下跨日边界略有偏差)。
fn local_today() -> String {
    let days = (now_ms() / 86_400_000) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", year, m, d)
}

pub fn save_resume(resume: &Value) {
    let r = resume.clone();
    mutate(|s| {
        if let Value::Object(root) = s {
            root.insert("resumePlayback".to_string(), r);
        }
    });
}

pub fn set_lyric_offset(song_id: &str, ms: Option<i64>) {
    let id = song_id.to_string();
    mutate(|s| {
        if let Some(Value::Object(offsets)) = s.get_mut("lyricOffsets") {
            match ms {
                Some(v) => {
                    offsets.insert(id, json!(v));
                }
                None => {
                    offsets.remove(&id);
                }
            }
        }
    });
}


#[cfg(test)]
mod recent_tests {
    use super::*;

    #[test]
    fn recent_plays_are_unbounded() {
        // 回归:最近播放曾被截断到 200 条,导致用户只能看到 200 首。
        // 现在写入 250 首必须完整保留 250 条。
        let mut recent: Vec<Value> = Vec::new();
        for i in 0..250 {
            let song = json!({ "id": format!("song-{i}"), "title": format!("t{i}") });
            push_recent(&mut recent, &song, i as i64);
        }
        assert_eq!(recent.len(), 250, "最近播放不应有 200 条上限");
        // 最新播的在最前
        assert_eq!(recent[0]["song"]["id"], json!("song-249"));
        assert_eq!(recent[249]["song"]["id"], json!("song-0"));
    }

    #[test]
    fn recent_plays_dedupe_keeps_newest_position() {
        let mut recent: Vec<Value> = Vec::new();
        push_recent(&mut recent, &json!({ "id": "a" }), 1);
        push_recent(&mut recent, &json!({ "id": "b" }), 2);
        // 重播 a:条数不增,a 被移到最前并更新时间
        push_recent(&mut recent, &json!({ "id": "a", "title": "A2" }), 3);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0]["song"]["id"], json!("a"));
        assert_eq!(recent[0]["song"]["title"], json!("A2"));
        assert_eq!(recent[0]["playedAt"], json!(3));
        assert_eq!(recent[1]["song"]["id"], json!("b"));
    }

    #[test]
    fn recent_entry_shape_matches_contract() {
        // 渲染层按 r.song 取数据,存裸 id 会让整页崩溃
        let mut recent: Vec<Value> = Vec::new();
        push_recent(&mut recent, &json!({ "id": "x", "title": "歌" }), 123);
        assert_eq!(recent.len(), 1);
        assert!(recent[0].get("song").is_some(), "必须有 song 字段");
        assert_eq!(recent[0]["playedAt"], json!(123));
    }
}
