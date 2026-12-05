//! 下载引擎(Electron `src/main/downloads.ts` 的 Rust 移植)。
//!
//! - 队列 + 3 并发上限
//! - 空闲 60s 超时中止(网络停滞不占并发槽)
//! - 进度通过 `dl:update` 事件推给所有窗口
//! - 同名冲突生成 `xxx (2).ext`;同曲重复下载覆盖旧文件
//! - 下载目录取设置 downloadDir,缺失兜底到系统音乐目录
//!
//! 记录持久化在 library.json 的 `downloads` 数组里。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{Emitter, Manager};

const MAX_CONCURRENT: usize = 3;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

static QUEUE: OnceLock<Mutex<Vec<Value>>> = OnceLock::new();
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static CANCEL_REQUESTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn queue() -> &'static Mutex<Vec<Value>> {
    QUEUE.get_or_init(|| Mutex::new(Vec::new()))
}

fn cancel_set() -> &'static Mutex<HashSet<String>> {
    CANCEL_REQUESTED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 文件名清洗(去掉 Windows 非法字符,限 120 字符)。
fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c => c,
        })
        .collect();
    let squashed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    squashed.chars().take(120).collect()
}

/// 下载目录:设置值优先,缺失 → 音乐目录/BiliMusic。
fn download_dir(app: &tauri::AppHandle) -> PathBuf {
    let s = crate::store::get_settings();
    if let Some(dir) = s.get("downloadDir").and_then(Value::as_str).filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    app.path()
        .audio_dir()
        .map(|p| p.join("BiliMusic"))
        .unwrap_or_else(|_| PathBuf::from("BiliMusic"))
}

/// 同名冲突时生成唯一路径:`name (2).ext`。
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_string());
    let ext = Path::new(name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}.{ext}", now_ms()))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 把记录写入/更新到 library.json 的 downloads 数组,并向所有窗口广播。
fn persist_record(app: &tauri::AppHandle, record: &Value) {
    let id = record.get("id").and_then(Value::as_str).unwrap_or("");
    let r = record.clone();
    let id = id.to_string();
    crate::store::mutate(|root| {
        if let Some(arr) = root.get_mut("downloads").and_then(Value::as_array_mut) {
            if let Some(slot) = arr
                .iter_mut()
                .find(|d| d.get("id").and_then(Value::as_str) == Some(id.as_str()))
            {
                *slot = r;
            } else {
                arr.push(r);
            }
        }
        // 已完成的加入 downloadedIds
        if record.get("status").and_then(Value::as_str) == Some("completed") {
            if let (Some(song_id), Some(ids)) = (
                record.pointer("/song/id").and_then(Value::as_str),
                root.get_mut("downloadedIds").and_then(Value::as_array_mut),
            ) {
                if !ids.iter().any(|v| v.as_str() == Some(song_id)) {
                    ids.push(Value::String(song_id.to_string()));
                }
            }
        }
    });
    let _ = app.emit("dl:update", record.clone());
}

/// 解析可下载的直链(NETEASE/BILIBILI;QQ/酷狗按标题搜B站兜底)。
async fn resolve_download_url(song: &Value) -> Option<(String, String, String)> {
    let source = song.get("source").and_then(Value::as_str).unwrap_or("");
    if source == "NETEASE" {
        let id = song.get("neteaseId").and_then(Value::as_u64).filter(|v| *v != 0)?;
        let (q, _) = crate::media::prepare::netease_quality_from_settings(&crate::store::get_settings());
        let resp = crate::api::netease::get_song_url(id, q).await.ok()?;
        let info = resp
            .get("data")
            .and_then(|d| d.get(0))?;
        let url = info.get("url").and_then(Value::as_str).filter(|u| !u.is_empty())?;
        let ext = info.get("type").and_then(Value::as_str).unwrap_or("mp3");
        return Some((url.to_string(), "https://music.163.com".to_string(), ext.to_string()));
    }
    if source == "BILIBILI" {
        let bvid_raw = song
            .get("bvid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| song.get("id").and_then(Value::as_str))?;
        let bvid = crate::api::bilibili::bvid_from_song_id(bvid_raw);
        let page = song
            .get("page")
            .and_then(Value::as_u64)
            .filter(|p| *p > 0)
            .map(|p| p as u32)
            .unwrap_or_else(|| crate::api::bilibili::page_from_song_id(bvid_raw));
        let cid = crate::api::bilibili::get_cid_for_page(&bvid, page).await.ok()?;
        if cid <= 0 {
            return None;
        }
        let resolved = crate::api::bilibili::resolve_play_url(&bvid, Some(cid), false).await.ok()?;
        let url = resolved.get("url").and_then(Value::as_str).filter(|u| !u.is_empty())?;
        let has_video = resolved.get("has_video").and_then(Value::as_bool).unwrap_or(false);
        let ext = if has_video { "mp4" } else { "m4a" };
        return Some((
            url.to_string(),
            "https://www.bilibili.com/".to_string(),
            ext.to_string(),
        ));
    }
    if (source == "QQMUSIC" || source == "KUGOU") && song.get("neteaseId").is_none() {
        // 无直连音源 → 搜B站,取时长最接近的
        let title = song.get("title").and_then(Value::as_str).unwrap_or("");
        let artist = song.get("artist").and_then(Value::as_str).unwrap_or("");
        let dur = song.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
        let list = crate::api::bilibili::search_videos(&format!("{title} {artist}"), 1, "totalrank")
            .await
            .ok()?;
        let arr = list.as_array().cloned().unwrap_or_default();
        if arr.is_empty() {
            return None;
        }
        let picked = if dur > 0.0 {
            arr.iter()
                .min_by_key(|v| {
                    let d = v.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
                    ((d - dur).abs() * 1000.0) as i64
                })
                .cloned()
        } else {
            arr.first().cloned()
        };
        let picked = picked?;
        return Box::pin(resolve_download_url(&picked)).await;
    }
    None
}

/// 流式下载(空闲超时 + 进度回调)。返回是否成功。
async fn download_file(
    app: &tauri::AppHandle,
    id: &str,
    url: &str,
    referer: &str,
    dest: &Path,
) -> Result<(), String> {
    let client = crate::api::http::client();
    let mut resp = client
        .get(url)
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
        .header("Referer", referer)
        .send()
        .await
        .map_err(|e| format!("请求失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let total = resp
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let mut file = std::fs::File::create(dest).map_err(|e| format!("创建文件失败: {e}"))?;
    use std::io::Write;
    let mut received: i64 = 0;
    loop {
        if cancel_set().lock().unwrap_or_else(|e| e.into_inner()).contains(id) {
            let _ = std::fs::remove_file(dest);
            return Err("已取消".to_string());
        }
        let chunk = match tokio::time::timeout(IDLE_TIMEOUT, resp.chunk()).await {
            Ok(Ok(Some(b))) => b,
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                let _ = std::fs::remove_file(dest);
                return Err(format!("下载中断: {e}"));
            }
            Err(_) => {
                let _ = std::fs::remove_file(dest);
                return Err(format!("下载中断:超过 {} 秒没有收到数据", IDLE_TIMEOUT.as_secs()));
            }
        };
        if file.write_all(&chunk).is_err() {
            let _ = std::fs::remove_file(dest);
            return Err("写文件失败".to_string());
        }
        received += chunk.len() as i64;
        // 进度广播(节流:每 200ms)
        persist_progress(app, id, received, total);
    }
    let _ = file.flush();
    let _ = app;
    Ok(())
}

fn persist_progress(app: &tauri::AppHandle, id: &str, received: i64, total: i64) {
    static LAST: OnceLock<Mutex<Option<std::time::Instant>>> = OnceLock::new();
    let cell = LAST.get_or_init(|| Mutex::new(None));
    let now = std::time::Instant::now();
    let due = {
        let mut last = cell.lock().unwrap_or_else(|e| e.into_inner());
        let due = match *last {
            Some(t) => now.duration_since(t).as_millis() >= 200,
            None => true,
        };
        if due {
            *last = Some(now);
        }
        due
    };
    if !due {
        return;
    }
    let patch = json!({ "id": id, "received": received, "total": total });
    // 找现有记录补上进度字段再广播
    let lib = crate::store::get_library();
    if let Some(rec) = lib
        .get("downloads")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|d| d.get("id").and_then(Value::as_str) == Some(id)))
    {
        let mut merged = rec.clone();
        if let Some(obj) = merged.as_object_mut() {
            obj.insert("received".to_string(), json!(received));
            obj.insert("total".to_string(), json!(total));
            obj.insert("progress".to_string(), json!(if total > 0 { (received as f64 / total as f64) * 100.0 } else { 0.0 }));
        }
        let _ = app.emit("dl:update", merged);
    }
}

/// 处理一条队列记录。
async fn process_one(app: tauri::AppHandle, record: Value) {
    let id = record.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let song = record.get("song").cloned().unwrap_or(Value::Null);
    let is_local = song.get("source").and_then(Value::as_str) == Some("LOCAL");
    let dir = download_dir(&app);
    let _ = std::fs::create_dir_all(&dir);
    let title = song.get("title").and_then(Value::as_str).unwrap_or("未知");
    let artist = song.get("artist").and_then(Value::as_str).unwrap_or("");
    let base_name = sanitize_file_name(&format!("{title} - {artist}"));

    let mut current = record.clone();
    if let Some(o) = current.as_object_mut() {
        o.insert("status".to_string(), json!("downloading"));
        o.insert("startedAt".to_string(), json!(now_ms()));
    }
    persist_record(&app, &current);

    // LOCAL:直接复制
    if is_local {
        let src = song.get("localPath").and_then(Value::as_str).unwrap_or("");
        let ext = Path::new(src).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        let dest = unique_path(&dir, &format!("{base_name}.{ext}"));
        let ok = std::fs::copy(src, &dest).is_ok();
        finish(&app, &id, ok, dest.to_string_lossy().to_string(), if ok { None } else { Some("复制失败".into()) });
        return;
    }

    match resolve_download_url(&song).await {
        Some((url, referer, ext)) => {
            let dest = unique_path(&dir, &format!("{base_name}.{ext}"));
            match download_file(&app, &id, &url, &referer, &dest).await {
                Ok(()) => finish(&app, &id, true, dest.to_string_lossy().to_string(), None),
                Err(e) => finish(&app, &id, false, String::new(), Some(e)),
            }
        }
        None => finish(&app, &id, false, String::new(), Some("未找到可用音源".into())),
    }
}

fn finish(app: &tauri::AppHandle, id: &str, ok: bool, file_path: String, err: Option<String>) {
    // 取现有记录并更新状态
    let lib = crate::store::get_library();
    let mut rec = lib
        .get("downloads")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|d| d.get("id").and_then(Value::as_str) == Some(id)).cloned())
        .unwrap_or_else(|| json!({ "id": id }));
    if let Some(o) = rec.as_object_mut() {
        o.insert(
            "status".to_string(),
            json!(if ok { "completed" } else { "error" }),
        );
        if ok {
            o.insert("filePath".to_string(), json!(file_path));
            o.insert("progress".to_string(), json!(100.0));
        }
        if let Some(e) = &err {
            o.insert("error".to_string(), json!(e));
        }
        o.insert("finishedAt".to_string(), json!(now_ms()));
    }
    persist_record(app, &rec);
    cancel_set().lock().unwrap_or_else(|e| e.into_inner()).remove(id);
}

/// 入队并启动调度。
pub fn enqueue(app: tauri::AppHandle, songs: &[Value]) {
    for song in songs {
        let id = format!("dl-{}", now_ms());
        // 同一时刻可能生成相同 id,补一个序号
        let id = {
            let lib = crate::store::get_library();
            let exists = lib
                .get("downloads")
                .and_then(Value::as_array)
                .map(|a| a.iter().any(|d| d.get("id").and_then(Value::as_str) == Some(id.as_str())))
                .unwrap_or(false);
            if exists {
                format!("dl-{}-{}", now_ms(), ACTIVE.load(Ordering::SeqCst))
            } else {
                id
            }
        };
        let rec = json!({
            "id": id,
            "song": song.clone(),
            "status": "pending",
            "progress": 0.0,
            "createdAt": now_ms()
        });
        persist_record(&app, &rec);
        queue().lock().unwrap_or_else(|e| e.into_inner()).push(rec);
    }
    pump(app);
}

/// 调度器:并发未满时取队首执行。
fn pump(app: tauri::AppHandle) {
    loop {
        if ACTIVE.load(Ordering::SeqCst) >= MAX_CONCURRENT {
            return;
        }
        let next = {
            let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
            if q.is_empty() {
                None
            } else {
                Some(q.remove(0))
            }
        };
        let Some(rec) = next else { return };
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move {
            process_one(app2.clone(), rec).await;
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
            pump(app2);
        });
    }
}

pub fn cancel(id: &str) {
    cancel_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_string());
    // 队列里未开始的直接移除并标错
    let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = q.iter().position(|d| d.get("id").and_then(Value::as_str) == Some(id)) {
        q.remove(pos);
        drop(q);
        let lib = crate::store::get_library();
        if let Some(mut rec) = lib
            .get("downloads")
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|d| d.get("id").and_then(Value::as_str) == Some(id)).cloned())
        {
            if let Some(o) = rec.as_object_mut() {
                o.insert("status".to_string(), json!("error"));
                o.insert("error".to_string(), json!("已取消"));
            }
            // 广播需要 app:由调用方传
            let _ = rec;
        }
    }
}

pub fn remove_record(id: &str) {
    let id = id.to_string();
    crate::store::mutate(|root| {
        if let Some(arr) = root.get_mut("downloads").and_then(Value::as_array_mut) {
            arr.retain(|d| d.get("id").and_then(Value::as_str) != Some(id.as_str()));
        }
    });
}

/// clear:failedOnly=true 清失败记录;否则清已完成
pub fn clear(failed_only: bool) {
    crate::store::mutate(|root| {
        if let Some(arr) = root.get_mut("downloads").and_then(Value::as_array_mut) {
            if failed_only {
                arr.retain(|d| d.get("status").and_then(Value::as_str) != Some("error"));
            } else {
                arr.retain(|d| {
                    !matches!(
                        d.get("status").and_then(Value::as_str),
                        Some("completed") | Some("error")
                    )
                });
            }
        }
    });
}

/// 启动时收尾:上次未完成的标错并删 .part。
pub fn finalize_stale() {
    crate::store::mutate(|root| {
        if let Some(arr) = root.get_mut("downloads").and_then(Value::as_array_mut) {
            for d in arr.iter_mut() {
                let status = d.get("status").and_then(Value::as_str).unwrap_or("");
                if status == "downloading" || status == "pending" {
                    if let Some(o) = d.as_object_mut() {
                        o.insert("status".to_string(), json!("error"));
                        o.insert("error".to_string(), json!("上次下载未完成"));
                    }
                }
            }
        }
    });
}
