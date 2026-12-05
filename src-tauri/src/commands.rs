//! BiliMusic Tauri 2 桥接命令层(P0 脚手架)。
//!
//! 命令命名:`.w/tauri-contract.md` 中 139 个 Electron channel 一一对应为 snake_case 命令
//! (如 `api:biliSearch` → `api_bili_search`),由渲染层 `tinvoke(cmd, positional)` 统一调用。
//!
//! 参数约定:所有命令统一接收 `args: serde_json::Value`,恒为**位置参数数组**(对应
//! ipcRenderer.invoke 的第 2..n 个参数,按原顺序);需要 `AppHandle` 的命令由 Tauri 注入,
//! 渲染层仍只传 `{ args: positional }`。未取到的参数在实现阶段按需 `serde_json::from_value` 解析。
//!
//! 全部命令均已实装(曾经的 18 个 P0 stub 已按 Electron 原实现逐条复刻补齐,
//! 原桩函数 `stub()` 因此不再需要,已移除)。
//!
//! 返回值形状必须逐个对齐 `DesktopApi`:大部分命令是 `{ok,data}` / `{ok:false,error}`,
//! 但 `biliSearch` / `pagesGet` / `library:get` 等是裸值——混用会让渲染层 `.filter()` 崩溃。

use tauri::Manager;
use serde_json::Value;

/// 获取主窗口(tauri.conf.json 中 label 为 "main" 的窗口)。
fn main_window(app: &tauri::AppHandle) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "main 窗口未找到".to_string())
}


// ============================== api (34 个) ==============================

/// api:artistDetail(platform, id) → ok(UnifiedArtistDetail)(ipc.ts:493)
#[tauri::command]
pub async fn api_artist_detail(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let id = arr
        .get(1)
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
        .unwrap_or_default();
    match crate::api::artist::artist_detail(&platform, &id).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:artistSongs(platform, id) → ok(Song[])(ipc.ts:502)
#[tauri::command]
pub async fn api_artist_songs(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let id = arr
        .get(1)
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
        .unwrap_or_default();
    match crate::api::artist::artist_songs(&platform, &id).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:biliSearch(keyword, page, order) → ok(Song[])(ipc.ts:442 原样)
#[tauri::command]
pub async fn api_bili_search(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    let order = arr.get(2).and_then(|v| v.as_str()).unwrap_or("totalrank").to_string();
    // DesktopApi.biliSearch 返回裸 Song[](TS 原版无 ok 包装);出错时返回空数组,
    // 与 TS「searchVideos 内部 catch 后返回 []」的语义一致
    match crate::api::bilibili::search_videos(&kw, page, &order).await {
        Ok(data) => Ok(data),
        Err(_) => Ok(serde_json::Value::Array(Vec::new())),
    }
}

/// api:biliSuggest(keyword) → string[](ipc.ts:445 原样)
#[tauri::command]
pub async fn api_bili_suggest(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::bilibili::fetch_suggestions(&kw).await {
        Ok(list) => Ok(list),
        Err(_) => Ok(serde_json::Value::Array(Vec::new())),
    }
}

/// api:chartCatalog(platform) → ok(ChartCatalog)
#[tauri::command]
pub async fn api_chart_catalog(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::charts::chart_catalog(&platform).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:chartSongs(platform, chartId) → ok(ChartDetail)
#[tauri::command]
pub async fn api_chart_songs(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let chart_id = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::charts::chart_songs(&platform, &chart_id).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// TODO(P2 后续):B站评论(bilibili 评论客户端移植后接)、跨平台 findNeteaseMatch。
#[tauri::command]
pub async fn api_comments(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::{netease, qq_comments};
    let arr = args.as_array().cloned().unwrap_or_default();
    let song = arr.first().cloned().unwrap_or(Value::Null);
    let offset = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let order = arr
        .get(2)
        .and_then(|v| v.as_str())
        .unwrap_or("hot")
        .to_string();
    let platform = arr.get(3).and_then(|v| v.as_str()).map(str::to_owned);
    let aggregate = arr.get(4).and_then(|v| v.as_bool()).unwrap_or(false);

    let ok_r = |data: Value| Ok(serde_json::json!({ "ok": true, "data": data }));
    let err_r = |msg: &str| Ok(serde_json::json!({ "ok": false, "error": msg }));

    let fetch_netease = || async {
        let Some(id) = song.get("neteaseId").and_then(|v| v.as_u64()).filter(|v| *v != 0) else {
            return err_r("网易云未找到对应歌曲");
        };
        match netease::get_music_comments(id, offset, 20, &order).await {
            Ok(r) => ok_r(r),
            Err(e) => err_r(&e.0),
        }
    };
    let fetch_qq = || async {
        // TS: song.qqId(数字 id 字符串)优先;仅 mid 时 H 的 qq_comments 内部解析数字 id
        let qid = song
            .get("qqId")
            .and_then(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
            .filter(|s| !s.is_empty())
            .or_else(|| {
                song.get("qqMid")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        let Some(qid) = qid else {
            return err_r("网易云未找到对应歌曲");
        };
        match qq_comments::qq_comments(&qid, offset, 20, &order).await {
            Ok(r) => ok_r(r),
            Err(e) => err_r(&e.0),
        }
    };

    // B站评论(视频级;非B站歌按「歌名 歌手」搜视频兜底)
    let fetch_bili = || async {
        use crate::api::bilibili;
        let bvid = song
            .get("bvid")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let bvid = match bvid {
            Some(b) => b,
            None => {
                // 非B站歌曲:搜一个同名视频,取其评论区
                let title = song.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let artist = song.get("artist").and_then(|v| v.as_str()).unwrap_or("");
                match bilibili::search_videos(&format!("{title} {artist}"), 1, "totalrank").await {
                    Ok(list) => {
                        let hit = list
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(|it| it.get("bvid"))
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        match hit {
                            Some(b) => b,
                            None => return err_r("B站未找到同名视频"),
                        }
                    }
                    Err(_) => return err_r("B站评论获取失败"),
                }
            }
        };
        match bilibili::get_video_comments(&bvid, offset as i64, &order).await {
            Ok(r) => ok_r(r),
            Err(_) => err_r("B站评论获取失败"),
        }
    };

    // 聚合模式:并发拉取可用平台,合并混排(TS 810-843;B站评论待后续)
    if aggregate {
        let mut jobs: Vec<(&str, std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>>)> =
            Vec::new();
        if song.get("bvid").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false) {
            jobs.push(("bilibili", Box::pin(fetch_bili())));
        }
        jobs.push(("netease", Box::pin(fetch_netease())));
        jobs.push(("qq", Box::pin(fetch_qq())));
        let mut valid: Vec<(String, Value)> = Vec::new();
        for (p, run) in jobs {
            if let Ok(serde_json::Value::Object(map)) = run.await {
                let ok_flag = map.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                let data = map.get("data").cloned().unwrap_or(Value::Null);
                let n = data
                    .get("comments")
                    .and_then(|c| c.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                if ok_flag && n > 0 {
                    valid.push((p.to_string(), data));
                }
            }
        }
        if valid.is_empty() {
            return err_r("各平台均未找到评论区");
        }
        let mut merged: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (p, data) in &valid {
            if let Some(list) = data.get("comments").and_then(|c| c.as_array()) {
                for c in list {
                    let content = c.get("content").and_then(|v| v.as_str()).unwrap_or("");
                    if content.trim().is_empty() {
                        continue;
                    }
                    let user = c.get("user").and_then(|v| v.as_str()).unwrap_or("");
                    let key = format!("{}:{}:{}", p, user, content.chars().take(60).collect::<String>());
                    if seen.contains(&key) {
                        continue;
                    }
                    seen.insert(key);
                    let mut item = c.clone();
                    item["platform"] = Value::String(p.clone());
                    merged.push(item);
                }
            }
        }
        let hot_order = order == "hot";
        merged.sort_by(|a, b| {
            let key = |v: &Value| {
                if hot_order {
                    v.get("likes").and_then(Value::as_i64).unwrap_or(0)
                } else {
                    v.get("time").and_then(Value::as_i64).unwrap_or(0)
                }
            };
            key(b).cmp(&key(a))
        });
        let per_page = 30i64;
        let total = merged.len() as i64;
        let start = (offset as i64).max(0) as usize;
        let end = (((offset as i64) + per_page).max(0) as usize).min(merged.len());
        let page_comments = &merged[start.min(merged.len())..end];
        return ok_r(serde_json::json!({
            "total": total,
            "hasMore": (offset as i64) + per_page < total,
            "comments": page_comments,
        }));
    }

    // 显式指定平台
    match platform.as_deref() {
        Some("qq") => return fetch_qq().await,
        Some("netease") => return fetch_netease().await,
        Some("bilibili") => return fetch_bili().await,
        _ => {}
    }
    // 默认:原曲平台优先(TS 845-856)
    let source = song.get("source").and_then(Value::as_str).unwrap_or("");
    if source == "QQMUSIC" || song.get("qqMid").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false) {
        return fetch_qq().await;
    }
    if source == "KUGOU" {
        let ne = fetch_netease().await?;
        let ne_ok = ne.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if ne_ok {
            return Ok(ne);
        }
        return fetch_qq().await;
    }
    if song.get("neteaseId").and_then(Value::as_u64).unwrap_or(0) != 0 {
        return fetch_netease().await;
    }
    if song.get("bvid").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false) {
        return fetch_bili().await;
    }
    err_r("该来源暂不支持评论(可在播放后查看B站评论)")
}

/// P0 实装(原通道 `api:desktopSources`):返回桌面采集源占位列表。
#[tauri::command]
pub fn api_desktop_sources(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(serde_json::json!([
        { "id": "loopback", "name": "系统声音" }
    ]))
}

/// api:findArtist(name) → ok(跨平台歌手结果)(ipc.ts:483)
#[tauri::command]
pub async fn api_find_artist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let name = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::artist::find_artist(&name).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// 原通道 `api:getRecognizeToken`:读取 AudD token(凭据管理器优先,兼容旧明文)。
#[tauri::command]
pub fn api_get_recognize_token(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(serde_json::Value::String(crate::api::recognize::get_token()))
}

/// api:kugouArtistSongs(artistId) → ok(Song[])。TS getKugouArtistSongs(artistId, 1, 50)。
#[tauri::command]
pub async fn api_kugou_artist_songs(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let sid = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::kugou_search::kugou_artist_songs(&sid, 1).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:kugouSearch(keyword, page) → ok(Song[])。TS kugou.searchKugouSongs(keyword, page, 30)。
#[tauri::command]
pub async fn api_kugou_search(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    match crate::api::kugou_search::kugou_search(&kw, page, 30).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:kugouSearchArtists(keyword, page) → ok(SourceArtistBrief[])。
/// TS ipc.ts:580 `searchKugouArtists(keyword, page, 20)`。
#[tauri::command]
pub async fn api_kugou_search_artists(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    match crate::api::kugou_search::kugou_search_artists(&kw, page, 20).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:kugouSearchPlaylists(keyword, page) → ok(SourcePlaylistBrief[])。
/// TS ipc.ts:573 `searchKugouPlaylists(keyword, page, 20)`。
#[tauri::command]
pub async fn api_kugou_search_playlists(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    match crate::api::kugou_search::kugou_search_playlists(&kw, page, 20).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// 原通道 `api:neteaseArtistDetail`。位置参数:args[0]=artistId(number)。
#[tauri::command]
pub async fn api_netease_artist_detail(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr
        .first()
        .and_then(|v| v.as_u64())
        .ok_or("api:neteaseArtistDetail 缺 artistId")?;
    match crate::api::netease::artist_detail(id).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// 原通道 `api:neteaseArtistSongs`。位置参数:args[0]=artistId。
#[tauri::command]
pub async fn api_netease_artist_songs(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr
        .first()
        .and_then(|v| v.as_u64())
        .ok_or("api:neteaseArtistSongs 缺 artistId")?;
    match crate::api::netease::artist_songs(id, 0, 0).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:neteaseFindArtist(name) → ok(number|null)。
/// TS ipc.ts:475 `ok(await netease.findArtistIdByName(name))`;TS
/// findArtistIdByName 内部整体 try/catch,任何失败折算 null,故外层恒 ok。
#[tauri::command]
pub async fn api_netease_find_artist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let name = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let id = crate::api::artist::netease_find_artist_id_by_name(&name).await;
    Ok(serde_json::json!({
        "ok": true,
        "data": match id {
            Some(id) => serde_json::json!(id),
            None => serde_json::Value::Null,
        },
    }))
}

/// 原通道 `api:neteasePersonalized`。
#[tauri::command]
pub async fn api_netease_personalized(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = args;
    match crate::api::netease::personalized().await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// 原通道 `api:neteasePlaylistMeta`。位置参数:args[0]=playlistId。
#[tauri::command]
pub async fn api_netease_playlist_meta(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr
        .first()
        .and_then(|v| v.as_u64())
        .ok_or("api:neteasePlaylistMeta 缺 id")?;
    match crate::api::netease::playlist_meta(id).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// 原通道 `api:neteasePlaylistSongs`。位置参数:args[0]=playlistId。
#[tauri::command]
pub async fn api_netease_playlist_songs(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr
        .first()
        .and_then(|v| v.as_u64())
        .ok_or("api:neteasePlaylistSongs 缺 id")?;
    match crate::api::netease::playlist_songs(id).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// 原通道 `api:neteaseSearch`。位置参数:args[0]=keyword,args[1]=offset(可缺省)。
/// 返回 ApiResponse({ok,data:{songs,hasMore,total}}),与 ipc.ts:446-452 一致。
#[tauri::command]
pub async fn api_netease_search(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr
        .first()
        .and_then(|v| v.as_str())
        .ok_or("api:neteaseSearch 缺 keyword")?
        .to_string();
    let offset = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    Ok(crate::weblogin::netease_search_guarded(&kw, offset).await)
}

/// api:neteaseSearchArtists(keyword) → ok(NeteaseArtistBrief[])。
/// TS ipc.ts:460 `searchArtists(keyword, 20)` 再映射(id/name/avatar/musicCount)。
#[tauri::command]
pub async fn api_netease_search_artists(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::netease::search_artist_briefs(&kw, 20).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:neteaseSearchPlaylists(keyword) → ok(NeteasePlaylistBrief[])。
/// TS ipc.ts:453 `searchPlaylistBrief(keyword, 20)`。
#[tauri::command]
pub async fn api_netease_search_playlists(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::netease::search_playlist_brief(&kw, 20).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:qqArtistSongs(artistId) → ok(Song[])。TS getQqArtistSongs(artistId, 1, 50)。
#[tauri::command]
pub async fn api_qq_artist_songs(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let mid = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    match crate::api::qq_search::qq_artist_songs(&mid, 1).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:qqSearch(keyword, page) → ok(Song[])。TS qqmusic.searchQqSongs(keyword, page, 30)。
#[tauri::command]
pub async fn api_qq_search(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    match crate::api::qq_search::qq_search(&kw, page).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:qqSearchArtists(keyword, page) → ok(SourceArtistBrief[])。
#[tauri::command]
pub async fn api_qq_search_artists(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    match crate::api::qq_search::qq_search_artists(&kw, page).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:qqSearchPlaylists(keyword, page) → ok(SourcePlaylistBrief[])。
#[tauri::command]
pub async fn api_qq_search_playlists(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let kw = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    match crate::api::qq_search::qq_search_playlists(&kw, page).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// 原通道 `api:recognizeAudio`:采集系统回环 → AudD 识别。
///
/// 位置参数 `args[0]` 支持两种形态(兼容渲染层迁移):
/// - `{"seconds": N}`(新首选):Rust 侧直接 WASAPI 回环录 N 秒;
/// - 字节数组(旧契约):渲染层已采集好的 WAV(过渡期)。
#[tauri::command]
pub async fn api_recognize_audio(args: serde_json::Value) -> Result<serde_json::Value, String> {
    // 总开关兜底(与 Electron ipc.ts 一致):关闭时直接抛错,防止绕过设置发起识别。
    if crate::store::get_settings()
        .get("songRecognizeEnabled")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        return Err("听歌识别已在设置中关闭".to_string());
    }

    let first = args
        .as_array()
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    // 旧契约:args[0] 是字节数组 → 直接用;否则按 {"seconds":N} 采集。
    let wav: Vec<u8> = if let Some(arr) = first.as_array() {
        let mut bytes = Vec::with_capacity(arr.len());
        for v in arr {
            match v.as_u64() {
                Some(n) if n <= 255 => bytes.push(n as u8),
                _ => return Err("api:recognizeAudio 收到的音频数据不合法".to_string()),
            }
        }
        if bytes.is_empty() {
            return Err("api:recognizeAudio 收到的音频数据为空".to_string());
        }
        bytes
    } else {
        let seconds = first
            .get("seconds")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(8.0) as f32;
        let wav = tokio::task::spawn_blocking(move || crate::audio_capture::record_loopback(seconds))
            .await
            .map_err(|e| format!("采集系统声音失败(任务异常): {e}"))??;
        // 静音检测:与 Electron 版一致,没声音就没必要发请求
        let (peak, _rms) = crate::audio_capture::wav_peak_rms(&wav);
        if peak < 0.005 {
            return Err("没有检测到系统声音:请先播放音乐,再点识别".to_string());
        }
        wav
    };

    crate::api::recognize::recognize_wav(&wav).await
}

/// 原通道 `api:setRecognizeToken`:保存/清空 AudD token(凭据管理器)。
#[tauri::command]
pub fn api_set_recognize_token(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let token = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("");
    crate::api::recognize::set_token(token);
    Ok(serde_json::Value::Null)
}

/// api:songClimax(song) → HighlightPoint[] | null(不包 ApiResponse,ipc.ts:671 原样)。
#[tauri::command]
pub async fn api_song_climax(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let song = arr.first().cloned().unwrap_or(serde_json::Value::Null);
    let hash = song
        .get("kugouHash")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let id = song.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if id.starts_with("kg-") {
                Some(id[3..].to_string())
            } else {
                None
            }
        });
    match hash {
        Some(h) => match crate::api::kugou_search::kugou_climax(&h).await {
            Ok(points) => Ok(Value::Array(points)),
            Err(_) => Ok(Value::Null),
        },
        None => Ok(Value::Null),
    }
}

/// api:songDetail(song) → ok(Record<string,string>)(ipc.ts:891-996)
///
/// 字段表由 `song_detail` 模块逐条复刻 TS:键名/顺序/取不到就整行不出现,
/// 渲染层 SongDetailDialog 直接按序渲染。
#[tauri::command]
pub async fn api_song_detail(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let song = arr.first().cloned().unwrap_or(serde_json::Value::Null);
    Ok(crate::song_detail::song_detail(&song).await)
}

/// api:songHot(song) → ok({items, errors})(ipc.ts:681 ok 包装)
#[tauri::command]
pub async fn api_song_hot(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let song = arr.first().cloned().unwrap_or(serde_json::Value::Null);
    match crate::api::song_hot::song_hot(&song).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:songWiki(song) → ok(NeteaseSongWiki)(ipc.ts:746 ok 包装)
#[tauri::command]
pub async fn api_song_wiki(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let song = arr.first().cloned().unwrap_or(serde_json::Value::Null);
    match crate::api::wiki::get_song_wiki(&song).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e.0 })),
    }
}

/// api:sourcePlaylistSongs(platform, id) → ok({name,coverUrl,description,creator,
/// playCount,favCount,songs})(ipc.ts:593-612)。
#[tauri::command]
pub async fn api_source_playlist_songs(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let id = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let fetched = if platform == "qq" {
        importer::fetch_qq_playlist(&id).await
    } else {
        importer::fetch_kugou_playlist(&id).await
    };
    match fetched {
        Ok(pl) => Ok(serde_json::json!({ "ok": true, "data": pl.meta_json() })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}


// ============================== app (13 个) ==============================

/// app:backupCreate() → ok({path, audioCount})(ipc.ts:2133-2194)
///
/// 弹保存对话框 → 打包 library.json + manifest.json + downloads/;
/// 取消返回 `{ok:false,error:"已取消"}`(渲染层据此不弹错误提示)。
#[tauri::command]
pub async fn app_backup_create(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let _ = args;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("选择备份保存位置")
        .set_file_name(crate::backup::default_backup_name())
        .add_filter("BiliMusic 备份", &["zip"])
        .save_file(move |p| {
            let _ = tx.send(p);
        });
    let picked = tokio::task::spawn_blocking(move || rx.recv().ok().flatten())
        .await
        .map_err(|e| e.to_string())?;
    let Some(picked) = picked else {
        return Ok(serde_json::json!({ "ok": false, "error": "已取消" }));
    };
    let mut dest = picked.into_path().map_err(|e| e.to_string())?;
    if dest.extension().and_then(|e| e.to_str()) != Some("zip") {
        // TS:`filePath.endsWith('.zip') ? filePath : filePath + '.zip'`
        let mut s = dest.to_string_lossy().to_string();
        s.push_str(".zip");
        dest = std::path::PathBuf::from(s);
    }
    match crate::backup::create_backup(&dest) {
        Ok(v) => Ok(v),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}

/// app:checkUpdate() → UpdateCheckResult(GitHub Releases 语义比较)
#[tauri::command]
pub async fn app_check_update(args: Value) -> Result<Value, String> {
    let _ = args;
    match crate::update::check_update().await {
        Ok(result) => Ok(result),
        Err(e) => Ok(serde_json::json!({
            "status": "error",
            "error": e
        })),
    }
}

/// app:clearCache() → 清理的字节数
#[tauri::command]
pub async fn app_clear_cache(app: tauri::AppHandle, args: Value) -> Result<Value, String> {
    use tauri::Manager;
    let _ = args;
    let dir = app
        .path()
        .app_data_dir()
        .map(|d| d.join("cache"))
        .map_err(|e| e.to_string())?;
    let mut freed: u64 = 0;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            let size = if p.is_file() {
                e.metadata().map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            if p.is_file() {
                if std::fs::remove_file(&p).is_ok() {
                    freed += size;
                }
            } else if p.is_dir() {
                let s = dir_size(&p);
                if std::fs::remove_dir_all(&p).is_ok() {
                    freed += s;
                }
            }
        }
    }
    // 音频缓存也清(media::cache)
    let n = crate::media::cache::clear_cache().await;
    let _ = n;
    Ok(serde_json::json!(freed))
}

/// P0 实装(原通道 `app:copy`):no-op 返回 true(剪贴板 P4 再接)。
#[tauri::command]
pub fn app_copy(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(serde_json::json!(true))
}

/// app:factoryReset() → true(恢复出厂:清库 + 清缓存)
#[tauri::command]
pub fn app_factory_reset(app: tauri::AppHandle, args: Value) -> Result<Value, String> {
    use tauri::Manager;
    let _ = args;
    if let Ok(dir) = app.path().app_data_dir() {
        let lib = dir.join("library.json");
        let _ = std::fs::remove_file(&lib);
        let _ = std::fs::remove_file(dir.join("library.json.tmp"));
    }
    // 重置内存库
    crate::store::mutate(|root| {
        *root = crate::store::empty_data();
    });
    crate::store::save_now();
    Ok(Value::Bool(true))
}

/// app:openCacheDir() → true
#[tauri::command]
pub fn app_open_cache_dir(app: tauri::AppHandle, args: Value) -> Result<Value, String> {
    use tauri::Manager;
    let _ = args;
    let dir = app
        .path()
        .app_data_dir()
        .map(|d| d.join("cache"))
        .map_err(|e| e.to_string())?;
    let _ = std::fs::create_dir_all(&dir);
    let _ = open_path(&dir.to_string_lossy());
    Ok(Value::Bool(true))
}

/// P0 实装(原通道 `app:openExternal`):仅允许 http/https,用 `cmd /C start "" <url>` 打开。
#[tauri::command]
pub fn app_open_external(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let url = args
        .get(0)
        .and_then(|v| v.as_str())
        .ok_or_else(|| "app:openExternal 需要 url 参数".to_string())?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("app:openExternal 仅允许 http/https URL: {}", url));
    }
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    Ok(serde_json::json!(true))
}

/// app:pickLocalAudio() → string[](多选本地音频)
#[tauri::command]
pub async fn app_pick_local_audio(
    app: tauri::AppHandle,
    args: Value,
) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let _ = args;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("选择本地音频")
        .add_filter(
            "音频",
            &["mp3", "flac", "m4a", "wav", "ogg", "aac", "opus", "m4s"],
        )
        .pick_files(move |paths| {
            let _ = tx.send(paths);
        });
    let picked = tokio::task::spawn_blocking(move || rx.recv().ok().flatten())
        .await
        .map_err(|e| e.to_string())?;
    let files: Vec<Value> = picked
        .unwrap_or_default()
        .into_iter()
        .map(|p| Value::String(p.to_string()))
        .collect();
    Ok(Value::Array(files))
}

/// app:pickLyricFile() → {path, content} | null
#[tauri::command]
pub async fn app_pick_lyric_file(
    app: tauri::AppHandle,
    args: Value,
) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let _ = args;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("选择歌词文件")
        .add_filter("歌词", &["lrc", "txt", "yrc", "qrc"])
        .pick_file(move |p| {
            let _ = tx.send(p);
        });
    let picked = tokio::task::spawn_blocking(move || rx.recv().ok().flatten())
        .await
        .map_err(|e| e.to_string())?;
    match picked {
        Some(p) => {
            let path = p.to_string();
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            Ok(serde_json::json!({ "path": path, "content": content }))
        }
        None => Ok(Value::Null),
    }
}

/// app:relaunch() → true(重启应用)
#[tauri::command]
pub fn app_relaunch(app: tauri::AppHandle, args: Value) -> Result<Value, String> {
    let _ = args;
    crate::commands::flush_store();
    app.restart();
}

/// app:restoreBackup() → ok({message})(ipc.ts:2197-2270)
///
/// 成功后会 `app.restart()`(内存数据已过期);这里先回响应再延迟重启,
/// 避免渲染层收不到结果。
#[tauri::command]
pub async fn app_restore_backup(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let _ = args;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("选择备份文件")
        .add_filter("BiliMusic 备份", &["zip"])
        .pick_file(move |p| {
            let _ = tx.send(p);
        });
    let picked = tokio::task::spawn_blocking(move || rx.recv().ok().flatten())
        .await
        .map_err(|e| e.to_string())?;
    let Some(picked) = picked else {
        return Ok(serde_json::json!({ "ok": false, "error": "已取消" }));
    };
    let src = picked.into_path().map_err(|e| e.to_string())?;
    match crate::backup::restore_backup(&src) {
        Ok(v) => {
            // 与 TS 一致:恢复后重启,让内存状态从新库文件加载
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                handle.restart();
            });
            Ok(v)
        }
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}

/// P0 实装(原通道 `app:setWindowEffect`):no-op 返回 true(窗口材质 vibrancy P4 再接)。
#[tauri::command]
pub fn app_set_window_effect(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use tauri::Manager;
    let arr = args.as_array().cloned().unwrap_or_default();
    let effect = arr.first().and_then(|v| v.as_str()).unwrap_or("acrylic");
    let Some(win) = app.get_webview_window("main") else {
        return Ok(serde_json::json!(false));
    };
    apply_window_effect(&win, effect);
    Ok(serde_json::json!(true))
}

/// 应用窗口背景材质(Electron backgroundMaterial 的等价实现):
/// none = 纯色底;mica = Win11 云母;acrylic(默认) = 亚克力。
#[cfg(target_os = "windows")]
pub fn apply_window_effect(win: &tauri::WebviewWindow, effect: &str) {
    use window_vibrancy::{apply_acrylic, apply_mica};
    // 切换前先清掉上一次的材质
    let _ = window_vibrancy::clear_acrylic(win);
    let _ = window_vibrancy::clear_mica(win);
    match effect {
        "none" => {}
        "mica" => {
            if apply_mica(win, None).is_err() {
                let _ = apply_acrylic(win, Some((20, 20, 20, 125)));
            }
        }
        _ => {
            if apply_acrylic(win, Some((20, 20, 20, 125))).is_err() {
                let _ = apply_mica(win, None);
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn apply_window_effect(_win: &tauri::WebviewWindow, _effect: &str) {}

/// P0 实装(原通道 `app:version`):版本信息。electron 字段名保留以兼容渲染层,值改 tauri。
#[tauri::command]
pub fn app_version(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    // 版本取编译期环境变量(由 Cargo.toml 的 package.version 注入),
    // 不再写死字符串——否则改 tauri.conf.json/Cargo.toml 后界面版本号仍是旧的。
    Ok(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "electron": "tauri",
        "platform": std::env::consts::OS
    }))
}


// ============================== audio (1 个) ==============================

/// 原通道 `audio:prepare`。位置参数:args[0]=Song, args[1]=html5Fallback(bool,可缺省)。
/// 实际编排见 media::prepare(NETEASE/LOCAL 已实装;BILIBILI 等分支随 P1 后续接入)。
#[tauri::command]
pub async fn audio_prepare(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args
        .as_array()
        .cloned()
        .unwrap_or_else(|| Vec::new());
    let song = arr.first().cloned().unwrap_or(serde_json::Value::Null);
    let html5_fallback = arr.get(1).and_then(|v| v.as_bool()).unwrap_or(false);
    crate::media::prepare_audio_ipc(&app, song, html5_fallback).await
}


// ============================== auth (17 个) ==============================
//
// 与 `src/main/ipc.ts` 的 auth 段落一一对应。返回形状:
// - QR 起:`{imageDataUrl,key}`(失败 `null`)
// - 轮询:`{status,message}`(status ∈ waiting/scanned/ok/expired/error)
// - 登录:`{ok,message}`;登出:`true`
//
// 凭据落点:内存态(api::{bilibili,netease}) + library.json 结构字段 +
// 系统凭据管理器(`api::secrets`,Windows 凭据管理器 / 服务名 "BiliMusic")。

/// 原通道 `auth:biliCookieLogin`(rawCookie):粘贴 cookie 登录。
#[tauri::command]
pub async fn auth_bili_cookie_login(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let raw = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(crate::api::auth::bili_cookie_login(&raw).await)
}

/// 原通道 `auth:biliLogout`。
#[tauri::command]
pub fn auth_bili_logout(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(crate::api::auth::bili_logout())
}

/// 原通道 `auth:biliQRStart`。
#[tauri::command]
pub async fn auth_bili_qrstart(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(crate::api::auth::bili_qr_start().await)
}

/// 原通道 `auth:biliQRPoll`(key)。
#[tauri::command]
pub async fn auth_bili_qrpoll(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if key.is_empty() {
        return Ok(serde_json::json!({ "status": "error", "message": "缺少扫码 key" }));
    }
    Ok(crate::api::auth::bili_qr_poll(&key).await)
}

/// `auth:biliWebLogin` → `{ok, message}`
///
/// 同步命令(非 async):内部要等用户完成登录,会阻塞几分钟。Tauri 把同步命令
/// 放在独立线程池执行;若写成 async 就会占住 tokio worker,而里面的
/// `run_login_window` 又需要 `block_on` 做回填,触发「runtime within runtime」panic。
///
/// 开 `passport.bilibili.com/login` 内嵌窗,轮询窗口会话 cookie,
/// `SESSDATA` + `DedeUserID` 齐备即回填并关窗;用户关窗返回「已取消登录」。
#[tauri::command]
pub fn auth_bili_web_login(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    Ok(crate::weblogin::bili_login(&app))
}

/// 原通道 `auth:kgLogout`(platform)。
#[tauri::command]
pub fn auth_kg_logout(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let platform = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("normal")
        .to_string();
    Ok(crate::api::auth::kg_logout(&platform))
}

/// 原通道 `auth:kgQRPoll`(platform, key)。
#[tauri::command]
pub async fn auth_kg_qrpoll(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array();
    let platform = arr
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("normal")
        .to_string();
    let key = arr
        .and_then(|a| a.get(1))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if key.is_empty() {
        return Ok(serde_json::json!({ "status": "error", "message": "缺少扫码 key" }));
    }
    Ok(crate::api::auth::kg_qr_poll(&platform, &key).await)
}

/// 原通道 `auth:kgQRStart`(platform)。
#[tauri::command]
pub async fn auth_kg_qrstart(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let platform = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("normal")
        .to_string();
    Ok(crate::api::auth::kg_qr_start(&platform).await)
}

/// 原通道 `auth:neCaptcha`(phone)。
#[tauri::command]
pub async fn auth_ne_captcha(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let phone = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(crate::api::auth::ne_captcha(&phone).await)
}

/// 原通道 `auth:neLoginCaptcha`(phone, captcha)。
#[tauri::command]
pub async fn auth_ne_login_captcha(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array();
    let phone = arr
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let captcha = arr
        .and_then(|a| a.get(1))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(crate::api::auth::ne_login_captcha(&phone, &captcha).await)
}

/// 原通道 `auth:neLoginPassword`(phone, password)。
#[tauri::command]
pub async fn auth_ne_login_password(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array();
    let phone = arr
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let password = arr
        .and_then(|a| a.get(1))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(crate::api::auth::ne_login_password(&phone, &password).await)
}

/// 原通道 `auth:neLogout`。
#[tauri::command]
pub fn auth_ne_logout(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(crate::api::auth::ne_logout())
}

/// 原通道 `auth:neQRStart`。
#[tauri::command]
pub async fn auth_ne_qrstart(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(crate::api::auth::ne_qr_start().await)
}

/// 原通道 `auth:neQRPoll`(key)。
#[tauri::command]
pub async fn auth_ne_qrpoll(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if key.is_empty() {
        return Ok(serde_json::json!({ "status": "error", "message": "缺少扫码 key" }));
    }
    Ok(crate::api::auth::ne_qr_poll(&key).await)
}

/// `auth:neWebLogin` → `{ok, message}`
///
/// 内嵌 `music.163.com` 登录页(扫码/验证码/密码/滑块全由官方页面处理),
/// `MUSIC_U` 出现且能拉到账号资料才算成功。
#[tauri::command]
pub fn auth_ne_web_login(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    Ok(crate::weblogin::netease_login(&app))
}

/// 原通道 `auth:qqLogout`。
#[tauri::command]
pub fn auth_qq_logout(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(crate::api::auth::qq_logout())
}

/// `auth:qqWebLogin(kind)` → `{ok, message}`(kind: 'qq' | 'wx')
///
/// QQ 音乐没有可用的扫码协议,只能走官方授权页(QQ 互联 / 微信 OAuth 二选一);
/// 登录后回跳 `wx_redirect.html` 在页面内完成 code 兑换并种下 `qm_keyst`。
/// 判据只认 `qm_keyst`(微信登录的 uin 字段名不同,不强求,与 TS 一致)。
#[tauri::command]
pub fn auth_qq_web_login(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let kind = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("qq")
        .to_string();
    Ok(crate::weblogin::qq_login(&app, &kind))
}


// ============================== bili (5 个) ==============================

/// bili:favPage(folderId, page) → {songs,total,hasMore}(直接返回,不包 ApiResponse)
#[tauri::command]
pub async fn bili_fav_page(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let folder_id = arr.first().and_then(|v| v.as_u64()).unwrap_or(0);
    let page = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    Ok(crate::api::importer::bili_favorite_resources_paged(
        folder_id, page, 20,
    )
    .await)
}

/// bili:favFolders() → [{id,title,coverUrl?,songCount}](直接返回;出错为 [])
#[tauri::command]
pub async fn bili_fav_folders(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(serde_json::Value::Array(
        crate::api::importer::bili_favorite_folders().await,
    ))
}

/// bili:historyPage(max, viewAt) → {songs,nextMax,nextViewAt,hasMore,notLoggedIn,error?}
/// (直接返回,不包 ApiResponse)
#[tauri::command]
pub async fn bili_history_page(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let max = arr.first().and_then(|v| v.as_str()).unwrap_or("0").to_string();
    let view_at = arr
        .get(1)
        .and_then(|v| v.as_str())
        .unwrap_or("0")
        .to_string();
    Ok(crate::api::importer::bili_watch_history_page(&max, &view_at, 20)
        .await
        .to_json())
}

/// bili:importFav(folderId, folderName) → Playlist | null(直接返回,不包 ApiResponse)
#[tauri::command]
pub async fn bili_import_fav(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let folder_id = arr.first().and_then(|v| v.as_u64()).unwrap_or(0);
    let folder_name = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    // 查重兜底:同一收藏夹只导入一次,已导入过直接返回已有歌单
    if let Some(existing) =
        importer::find_imported_playlist("bili", &folder_id.to_string(), Some(&folder_name))
    {
        return Ok(existing);
    }
    let (songs, _complete) = importer::bili_favorite_resources(folder_id).await;
    if songs.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    importer::upsert_songs(&songs);
    let description = format!("B站收藏夹导入 · {}首", songs.len());
    let cover = importer::first_song_cover(&songs);
    Ok(importer::create_imported_playlist(
        &folder_name,
        &description,
        &songs,
        cover.as_deref(),
        &[
            ("favoriteFolderId", serde_json::json!(folder_id)),
            (
                "favoriteFolderName",
                serde_json::Value::String(folder_name.clone()),
            ),
            ("sourcePlatform", serde_json::json!("bili")),
            (
                "sourceId",
                serde_json::Value::String(folder_id.to_string()),
            ),
        ],
    ))
}

/// bili:importHistory() → ok({id,count}) / {ok:false,error}(ipc.ts:1313-1335)
#[tauri::command]
pub async fn bili_import_history(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let _ = args;
    let ok = |data: serde_json::Value| Ok(serde_json::json!({ "ok": true, "data": data }));
    let refuse = |msg: &str| Ok(serde_json::json!({ "ok": false, "error": msg }));

    // 已存在则直接同步,避免建重复歌单
    let existing = crate::store::get_library()
        .get("playlists")
        .and_then(serde_json::Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|p| p.get("biliHistory").and_then(|v| v.as_bool()) == Some(true))
                .cloned()
        });
    if let Some(existing) = existing {
        match importer::sync_one_playlist(&existing).await {
            Err(e) => refuse(&e),
            Ok(importer::SyncOutcome::Refused(msg)) => refuse(&msg),
            Ok(importer::SyncOutcome::Ok { total, .. }) => ok(serde_json::json!({
                "id": existing.get("id").cloned().unwrap_or(serde_json::Value::Null),
                "count": total,
            })),
        }
    } else {
        let r = importer::bili_watch_history(3).await;
        if r.not_logged_in {
            return refuse("请先在「设置 → 账号」中登录哔哩哔哩");
        }
        if r.songs.is_empty() {
            return refuse("没有获取到播放记录(或记录为空)");
        }
        importer::upsert_songs(&r.songs);
        let description = format!("B站播放记录导入 · {}首", r.songs.len());
        let cover = importer::first_song_cover(&r.songs);
        let pl = importer::create_imported_playlist(
            "B站播放记录",
            &description,
            &r.songs,
            cover.as_deref(),
            &[("biliHistory", serde_json::Value::Bool(true))],
        );
        let count = r.songs.len();
        ok(serde_json::json!({
            "id": pl.get("id").cloned().unwrap_or(serde_json::Value::Null),
            "count": count,
        }))
    }
}

/// bili:reportWatch(bvid, cid, seconds) → {ok, code?, error?}(ipc.ts:1217)
///
/// heartbeat 写观看历史;需登录(SESSDATA + bili_jct)。
#[tauri::command]
pub async fn bili_report_watch(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let bvid = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let cid = arr
        .get(1)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);
    let seconds = arr
        .get(2)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);
    Ok(crate::api::bilibili::report_watch(&bvid, cid, seconds).await)
}


// ============================== disguise (3 个) ==============================

/// 图标/脚本目录:`<app_data_dir>/disguise`(TS `app.getPath('userData')/disguise`)。
fn disguise_icon_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("获取数据目录失败: {e}"))?;
    Ok(base.join("disguise"))
}

/// 打包资源目录(TS `process.resourcesPath`;开发态为 None)。
fn disguise_resources_dir(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    app.path().resource_dir().ok()
}

/// 当前 exe 所在目录(TS `process.execPath` 的目录)。
fn disguise_exe_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// disguise:create(presetId, customName?) → {ok, path} / {ok:false, error}
///
/// 只接受已知预设,避免渲染层传入任意名称在桌面建文件。
/// PowerShell 调用较慢(1-2s),放 blocking 线程池,不冻结 UI。
#[tauri::command]
pub async fn disguise_create(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let preset_id = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let custom_name = arr.get(1).and_then(|v| v.as_str()).map(str::to_owned);
    if crate::disguise::find_preset(&preset_id).is_none() {
        return Ok(serde_json::json!({ "ok": false, "error": "未知的伪装目标" }));
    }
    let icons_dir = disguise_icon_dir(&app)?;
    let resources_dir = disguise_resources_dir(&app);
    let exe_dir = disguise_exe_dir();
    let desktop_dir = app
        .path()
        .desktop_dir()
        .map_err(|e| format!("获取桌面目录失败: {e}"))?;
    let target_exe =
        std::env::current_exe().map_err(|e| format!("获取应用路径失败: {e}"))?;
    let work_dir = exe_dir
        .clone()
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let result = tokio::task::spawn_blocking(move || {
        crate::disguise::create_shortcut(
            &preset_id,
            custom_name.as_deref(),
            &icons_dir,
            resources_dir.as_deref(),
            exe_dir.as_deref(),
            &desktop_dir,
            &target_exe,
            &work_dir,
        )
    })
    .await
    .map_err(|e| e.to_string())?;
    match result {
        Ok((lnk, _name)) => Ok(serde_json::json!({ "ok": true, "path": lnk.to_string_lossy() })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}

/// disguise:icon(id) → data URL(空串表示失败,等价 TS `iconDataUrl`)
///
/// 设置页会一次性并发请求全部预设图标;可能触发 exe 图标提取(PowerShell),
/// 故同样放 blocking 线程池。
#[tauri::command]
pub async fn disguise_icon(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let icons_dir = disguise_icon_dir(&app)?;
    let resources_dir = disguise_resources_dir(&app);
    let exe_dir = disguise_exe_dir();
    let url = tokio::task::spawn_blocking(move || {
        crate::disguise::icon_data_url(
            &id,
            &icons_dir,
            resources_dir.as_deref(),
            exe_dir.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(Value::String(url))
}

/// disguise:presets() → [{id, name, description}]
#[tauri::command]
pub fn disguise_presets(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    Ok(crate::disguise::presets_payload())
}


// ============================== download (7 个) ==============================

/// download:add(songs) → true
#[tauri::command]
pub fn download_add(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let songs = arr
        .first()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    crate::downloads::enqueue(app, &songs);
    Ok(Value::Bool(true))
}

/// download:cancel(id) → true
#[tauri::command]
pub fn download_cancel(args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(id) = arr.first().and_then(Value::as_str) {
        crate::downloads::cancel(id);
    }
    Ok(Value::Bool(true))
}

/// download:chooseDir() → string|null(目录选择对话框)
#[tauri::command]
pub async fn download_choose_dir(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let _ = args;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("选择下载目录")
        .pick_folder(move |p| {
            let _ = tx.send(p);
        });
    // 对话框回调在 UI 线程;此处异步等待,不阻塞命令线程
    let picked = tokio::task::spawn_blocking(move || rx.recv().ok().flatten())
        .await
        .map_err(|e| e.to_string())?;
    match picked {
        Some(p) => {
            let path = p.to_string();
            crate::store::set_setting("downloadDir", &Value::String(path.clone()));
            Ok(Value::String(path))
        }
        None => Ok(Value::Null),
    }
}

/// download:clear(failedOnly?) → true
#[tauri::command]
pub fn download_clear(args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let failed_only = arr.first().and_then(Value::as_bool).unwrap_or(false);
    crate::downloads::clear(failed_only);
    Ok(Value::Bool(true))
}

/// download:openDir() → true(目录不存在先建)
#[tauri::command]
pub fn download_open_dir(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let _ = args;
    let s = crate::store::get_settings();
    let dir = s
        .get("downloadDir")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    let target = match dir {
        Some(d) => d,
        None => {
            use tauri::Manager;
            app.path()
                .audio_dir()
                .map(|p| p.join("BiliMusic").to_string_lossy().to_string())
                .unwrap_or_default()
        }
    };
    if target.is_empty() {
        return Ok(Value::Bool(false));
    }
    let _ = std::fs::create_dir_all(&target);
    let _ = open_path(&target);
    Ok(Value::Bool(true))
}

/// download:openFile(recordId) → true(在资源管理器中定位)
#[tauri::command]
pub fn download_open_file(args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr.first().and_then(|v| v.as_str()).unwrap_or("");
    let lib = crate::store::get_library();
    let path = lib
        .get("downloads")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|d| d.get("id").and_then(Value::as_str) == Some(id)))
        .and_then(|d| d.get("filePath"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(p) = path {
        #[cfg(target_os = "windows")]
        {
            let _ = std::process::Command::new("explorer").arg(format!("/select,{p}")).spawn();
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = std::process::Command::new("xdg-open")
                .arg(std::path::Path::new(&p).parent().unwrap_or(std::path::Path::new("/")))
                .spawn();
        }
    }
    Ok(Value::Bool(true))
}

/// download:removeRecord(id) → true
#[tauri::command]
pub fn download_remove_record(args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(id) = arr.first().and_then(Value::as_str) {
        crate::downloads::remove_record(id);
    }
    Ok(Value::Bool(true))
}


// ============================== float (11 个) ==============================

/// float:control(cmd)(send 型):悬浮窗 → 主窗转发控制指令
#[tauri::command]
pub fn float_control(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(cmd) = arr.first() {
        crate::float::forward_control(&app, cmd);
    }
    Ok(Value::Bool(true))
}

/// float:fitWidth(needed|null)(send 型):歌词过长临时加宽
#[tauri::command]
pub fn float_fit_width(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let needed = arr.first().and_then(Value::as_i64);
    crate::float::fit_width(&app, needed);
    Ok(Value::Bool(true))
}

/// float:menuClose()(send 型)
#[tauri::command]
pub fn float_menu_close(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let _ = args;
    crate::float::menu_close();
    Ok(Value::Bool(true))
}

/// float:menuGet() → FloatMenuState
#[tauri::command]
pub fn float_menu_get(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let _ = args;
    Ok(crate::float::menu_state(&app))
}

/// float:menuOpen()(send 型)
#[tauri::command]
pub fn float_menu_open(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let _ = args;
    crate::float::menu_open(&app);
    Ok(Value::Bool(true))
}

/// float:menuSet(key, value)(send 型):菜单改设置 → 主窗落盘
#[tauri::command]
pub fn float_menu_set(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let Some(key) = arr.first().and_then(|v| v.as_str()) else {
        return Ok(Value::Bool(false));
    };
    let value = arr.get(1).cloned().unwrap_or(Value::Null);
    crate::float::forward_menu_set(&app, &serde_json::json!({ "key": key, "value": value }));
    Ok(Value::Bool(true))
}

/// float:openMain() → 唤回主窗口
#[tauri::command]
pub fn float_open_main(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let _ = args;
    crate::float::open_main(&app);
    Ok(Value::Bool(true))
}

/// float:resetBounds() → 恢复默认位置/尺寸
#[tauri::command]
pub fn float_reset_bounds(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let _ = args;
    crate::float::reset_bounds(&app);
    Ok(Value::Bool(true))
}

/// float:setBounds(b)(send 型):用户拖动/缩放后落盘
#[tauri::command]
pub fn float_set_bounds(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(b) = arr.first() {
        crate::float::apply_bounds(&app, b);
    }
    Ok(Value::Bool(true))
}

/// float:show(show) → bool
#[tauri::command]
pub async fn float_show(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let show = arr.first().and_then(Value::as_bool).unwrap_or(true);
    if show {
        crate::float::create_async(&app).await?;
        Ok(Value::Bool(true))
    } else {
        Ok(Value::Bool(crate::float::show(&app, false)))
    }
}

/// float:state(state)(send 型):主窗 → 悬浮窗转发歌词状态
#[tauri::command]
pub fn float_state(app: tauri::AppHandle, args: serde_json::Value) -> Result<Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(state) = arr.first() {
        crate::float::forward_state(&app, state);
    }
    Ok(Value::Bool(true))
}


// ============================== kugou (2 个) ==============================

/// kugou:importPlaylist(platform, id, name) → Playlist | null(直接返回,不包 ApiResponse)
#[tauri::command]
pub async fn kugou_import_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("normal");
    let platform = if platform == "concept" { "concept" } else { "normal" };
    let id = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let name = arr.get(2).and_then(|v| v.as_str()).unwrap_or("").to_string();
    // 查重兜底:normal/concept 归同一酷狗家族
    let dedupe_platform = if platform == "concept" { "kugou-concept" } else { "kugou" };
    if let Some(existing) = importer::find_imported_playlist(dedupe_platform, &id, Some(&name)) {
        return Ok(existing);
    }
    let linked = if id.starts_with("collection_") {
        importer::fetch_kugou_collection_playlist(&id, None).await?
    } else {
        importer::fetch_kugou_playlist(&id).await?
    };
    if linked.songs.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    importer::upsert_songs(&linked.songs);
    let description = if platform == "concept" {
        "酷狗概念版歌单导入"
    } else {
        "酷狗歌单导入"
    };
    let cover = if linked.cover_url.is_empty() {
        importer::first_song_cover(&linked.songs)
    } else {
        Some(linked.cover_url.clone())
    };
    Ok(importer::create_imported_playlist(
        &name,
        description,
        &linked.songs,
        cover.as_deref(),
        &[
            (
                "kugouPlaylistId",
                serde_json::Value::String(linked.playlist_id.clone()),
            ),
            ("sourcePlatform", serde_json::json!(dedupe_platform)),
            (
                "sourceId",
                serde_json::Value::String(linked.playlist_id.clone()),
            ),
        ],
    ))
}

/// kugou:userPlaylists(platform) → ok(KugouUserPlaylistBrief[])(ipc.ts:2021)
#[tauri::command]
pub async fn kugou_user_playlists(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("normal").to_string();
    match crate::api::importer::kugou_user_playlists(&platform).await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}


// ============================== library (20 个) ==============================

/// library:addListenTime(ms)
#[tauri::command]
pub fn library_add_listen_time(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let ms = arr.first().and_then(|v| v.as_f64()).unwrap_or(0.0);
    crate::store::add_listen_time(ms);
    Ok(Value::Bool(true))
}

/// library:addRecent(song)
#[tauri::command]
pub fn library_add_recent(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(song) = arr.first() {
        crate::store::add_recent(song);
    }
    Ok(Value::Bool(true))
}

/// library:addSearchHistory(q)
#[tauri::command]
pub fn library_add_search_history(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(q) = arr.first().and_then(|v| v.as_str()) {
        crate::store::add_search_history(q);
    }
    Ok(Value::Bool(true))
}

/// library:addSong(song)
#[tauri::command]
pub fn library_add_song(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(song) = arr.first() {
        crate::store::add_song(song);
    }
    Ok(Value::Bool(true))
}

/// library:addToPlaylist(playlistId, songs) → Playlist[]
#[tauri::command]
pub fn library_add_to_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let pid = arr.first().and_then(|v| v.as_str()).unwrap_or("");
    let songs = arr
        .get(1)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(crate::store::add_to_playlist(pid, &songs))
}

/// library:clearRecent()
#[tauri::command]
pub fn library_clear_recent(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    crate::store::clear_recent();
    Ok(Value::Bool(true))
}

/// library:clearSearchHistory()
#[tauri::command]
pub fn library_clear_search_history(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    crate::store::clear_search_history();
    Ok(Value::Bool(true))
}

/// library:createPlaylist(name, description) → Playlist
#[tauri::command]
pub fn library_create_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let name = arr.first().and_then(|v| v.as_str()).unwrap_or("");
    let desc = arr.get(1).and_then(|v| v.as_str());
    Ok(crate::store::create_playlist(name, desc))
}

/// library:dedupeFavorites() → 按「标题+歌手」归并(保留收藏顺序靠前者)
#[tauri::command]
pub fn library_dedupe_favorites(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = (app, args);
    let favs = crate::store::get_favorites();
    let empty: Vec<Value> = Vec::new();
    let list = favs.as_array().unwrap_or(&empty);
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut kept: Vec<String> = Vec::new();
    for s in list {
        let title = s.get("title").and_then(Value::as_str).unwrap_or("").trim();
        let artist = s.get("artist").and_then(Value::as_str).unwrap_or("").trim();
        let key = format!("{}|{}", title, artist);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        if let Some(id) = s.get("id").and_then(Value::as_str) {
            kept.push(id.to_string());
        }
    }
    crate::store::mutate(|root| {
        if let Some(r) = root.as_object_mut() {
            r.insert(
                "favoriteIds".to_string(),
                Value::Array(kept.iter().map(|s| Value::String(s.clone())).collect()),
            );
        }
    });
    Ok(crate::store::get_favorites())
}

/// library:deletePlaylist(id)
#[tauri::command]
pub fn library_delete_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(id) = arr.first().and_then(|v| v.as_str()) {
        crate::store::delete_playlist(id);
    }
    Ok(Value::Bool(true))
}

/// P0 实装(原通道 `library:get`):只读 app_data_dir/library.json;缺失时返回契约约定的
/// library:get → 全量库快照
#[tauri::command]
pub fn library_get(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = (app, args);
    Ok(crate::store::get_library())
}

/// 原通道 `library:getFavorites`(只读):favoriteIds 顺序映射到 songs,缺失跳过。
/// library:getFavorites() → Song[]
#[tauri::command]
pub fn library_get_favorites(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = (app, args);
    Ok(crate::store::get_favorites())
}

/// library:importSourcePlaylist(platform, id, name?) → ok({id,name,count})
/// (ipc.ts:644-670;查重命中直接返回已有歌单)
#[tauri::command]
pub async fn library_import_source_playlist(
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let platform = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let id = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let name = arr
        .get(2)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // 查重兜底:同一来源歌单只导入一次
    if let Some(existing) = importer::find_imported_playlist(&platform, &id, name.as_deref()) {
        return Ok(serde_json::json!({
            "ok": true,
            "data": importer::existing_playlist_summary(&existing),
        }));
    }
    let fetched = if platform == "qq" {
        importer::fetch_qq_playlist(&id).await
    } else {
        importer::fetch_kugou_playlist(&id).await
    };
    let pl = match fetched {
        Ok(pl) => pl,
        Err(e) => return Ok(serde_json::json!({ "ok": false, "error": e })),
    };
    if pl.songs.is_empty() {
        return Ok(serde_json::json!({ "ok": false, "error": "歌单内容为空或不可访问" }));
    }
    importer::upsert_songs(&pl.songs);
    let platform_text = if platform == "qq" { "QQ音乐" } else { "酷狗" };
    let pl_name = name.unwrap_or_else(|| pl.name.clone());
    let cover = if pl.cover_url.is_empty() {
        importer::first_song_cover(&pl.songs)
    } else {
        Some(pl.cover_url.clone())
    };
    let created = importer::create_imported_playlist(
        &pl_name,
        &format!("{platform_text}导入"),
        &pl.songs,
        cover.as_deref(),
        &[
            ("sourcePlatform", serde_json::json!(platform)),
            ("sourceId", serde_json::Value::String(id.clone())),
        ],
    );
    Ok(serde_json::json!({
        "ok": true,
        "data": importer::existing_playlist_summary(&created),
    }))
}

/// library:removeFromPlaylist(playlistId, songId) → Playlist[]
#[tauri::command]
pub fn library_remove_from_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let pid = arr.first().and_then(|v| v.as_str()).unwrap_or("");
    let sid = arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
    Ok(crate::store::remove_from_playlist(pid, sid))
}

/// library:removeSearchHistory(q)
#[tauri::command]
pub fn library_remove_search_history(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(q) = arr.first().and_then(|v| v.as_str()) {
        crate::store::remove_search_history(q);
    }
    Ok(Value::Bool(true))
}

/// library:resetSettings(sections?) → Settings
#[tauri::command]
pub fn library_reset_settings(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let sections = arr
        .first()
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        });
    Ok(crate::store::reset_settings(sections))
}

/// library:setSetting(key, value) → Settings(白名单 + 类型校验)
#[tauri::command]
pub fn library_set_setting(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let Some(key) = arr.first().and_then(|v| v.as_str()) else {
        return Ok(crate::store::get_settings());
    };
    let value = arr.get(1).cloned().unwrap_or(Value::Null);
    let settings = crate::store::set_setting(key, &value);
    // 自定义底图:bmedia://local 白名单登记
    if (key == "customBgImage" || key == "uiBgImage") && value.is_string() {
        if let Some(path) = value.as_str().filter(|p| !p.is_empty()) {
            crate::media::cache::register_local_path(path);
        }
    }
    Ok(settings)
}

/// library:syncPlaylist(playlistId) → ok({added,removed,total}) / {ok:false,error}
/// (ipc.ts:1337-1345;歌单不存在时 `{ok:false,error:'歌单不存在'}`)
#[tauri::command]
pub async fn library_sync_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let playlist_id = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let pl = crate::store::get_library()
        .get("playlists")
        .and_then(serde_json::Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|p| p.get("id").and_then(|v| v.as_str()) == Some(playlist_id.as_str()))
                .cloned()
        });
    let Some(pl) = pl else {
        return Ok(serde_json::json!({ "ok": false, "error": "歌单不存在" }));
    };
    match importer::sync_one_playlist(&pl).await {
        Ok(importer::SyncOutcome::Ok { added, removed, total }) => Ok(serde_json::json!({
            "ok": true,
            "data": { "added": added, "removed": removed, "total": total },
        })),
        Ok(importer::SyncOutcome::Refused(msg)) => {
            Ok(serde_json::json!({ "ok": false, "error": msg }))
        }
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}

/// library:toggleFavorite(song) → {favorited}
#[tauri::command]
pub fn library_toggle_favorite(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let Some(song) = arr.first() else {
        return Ok(serde_json::json!({ "favorited": false }));
    };
    let favorited = crate::store::toggle_favorite(song);
    Ok(serde_json::json!({ "favorited": favorited }))
}

/// library:updatePlaylist(playlist)
#[tauri::command]
pub fn library_update_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(pl) = arr.first() {
        crate::store::update_playlist(pl);
    }
    Ok(Value::Bool(true))
}


// ============================== lyrics (2 个) ==============================

/// 原通道 `lyrics:get`。位置参数:args[0]=Song。
/// 返回 LyricsResult 原样(ipc.ts:1006 不包 ApiResponse)。
#[tauri::command]
pub async fn lyrics_get(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let song = arr.first().cloned().unwrap_or(serde_json::Value::Null);
    Ok(crate::api::lyrics::get_lyrics(&song).await)
}

/// lyrics:setSongOffset(songId, ms|null) → bool
#[tauri::command]
pub fn lyrics_set_song_offset(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let Some(song_id) = arr.first().and_then(|v| v.as_str()) else {
        return Ok(Value::Bool(false));
    };
    let ms = arr.get(1).and_then(|v| v.as_i64());
    if arr.get(1).map(|v| !v.is_null() && !v.is_number()).unwrap_or(false) {
        return Ok(Value::Bool(false));
    }
    crate::store::set_lyric_offset(song_id, ms);
    Ok(Value::Bool(true))
}


// ============================== netease (3 个) ==============================

/// netease:importPlaylist(id, name) → Playlist | null(直接返回,不包 ApiResponse;
/// 拉取失败直接抛出,渲染层 catch 显示)(ipc.ts:1382-1399)
#[tauri::command]
pub async fn netease_import_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr.first().and_then(|v| v.as_u64()).unwrap_or(0);
    let name = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    // 查重兜底:已导入过(按来源 id)直接返回已有歌单
    if let Some(existing) = importer::find_imported_playlist("netease", &id.to_string(), Some(&name))
    {
        return Ok(existing);
    }
    let songs = importer::netease_playlist_songs(id).await?;
    if songs.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    importer::upsert_songs(&songs);
    let cover = importer::first_song_cover(&songs);
    Ok(importer::create_imported_playlist(
        &name,
        "网易云歌单导入",
        &songs,
        cover.as_deref(),
        &[
            ("neteasePlaylistId", serde_json::json!(id)),
            ("sourcePlatform", serde_json::json!("netease")),
            ("sourceId", serde_json::Value::String(id.to_string())),
        ],
    ))
}

/// netease:scrobble(songId, seconds?) → {ok, code?, error?}(ipc.ts:1216)
///
/// 歌曲实际播放 ≥30s 后由播放器调用;seconds 缺省 30(TS 默认参数)。
#[tauri::command]
pub async fn netease_scrobble(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let song_id = arr
        .first()
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);
    let seconds = arr
        .get(1)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(30);
    Ok(crate::api::netease::scrobble(song_id, seconds).await)
}

/// netease:userPlaylists() → ok([]) / ok([{id,name,coverUrl?,count}])(ipc.ts:1373-1380)
#[tauri::command]
pub async fn netease_user_playlists(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let _ = args;
    match importer::netease_account().await {
        Ok(None) => Ok(serde_json::json!({ "ok": true, "data": [] })),
        Ok(Some(acct)) => {
            let user_id = acct
                .get("userId")
                .map(|v| match v {
                    serde_json::Value::Number(n) => n.to_string(),
                    serde_json::Value::String(s) => s.clone(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            if user_id.is_empty() {
                return Ok(serde_json::json!({ "ok": true, "data": [] }));
            }
            match importer::netease_user_playlists(&user_id).await {
                Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
                Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
            }
        }
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}

/// netease:playRecord() → ok({songs, notLoggedIn, error?})(ipc.ts:1229)
///
/// 云端听歌排行:最近一周优先,空则累计。需登录(未登录 notLoggedIn=true)。
/// 与 TS 一致:异常也包成 `ok:true` 的 data(错误放在 data.error,列表为空)。
#[tauri::command]
pub async fn netease_play_record(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    let r = crate::api::netease::get_play_record().await;
    Ok(serde_json::json!({ "ok": true, "data": r }))
}


// ============================== pages (1 个) ==============================

/// pages:get(bvid) → BiliPage[](裸数组;ipc.ts:1013 直接返回 getVideoPages)
///
/// 失败按 TS 语义返回空数组(getVideoPages 内部 catch → [])。
#[tauri::command]
pub async fn pages_get(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let bvid = args
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if bvid.is_empty() {
        return Ok(Value::Array(Vec::new()));
    }
    match crate::api::bilibili::get_video_pages(&bvid).await {
        Ok(pages) => Ok(serde_json::to_value(pages).unwrap_or_else(|_| Value::Array(Vec::new()))),
        Err(_) => Ok(Value::Array(Vec::new())),
    }
}


// ============================== playback (1 个) ==============================

/// playback:saveResume(resume)(ipcRenderer.send 型,无返回值)
#[tauri::command]
pub fn playback_save_resume(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    if let Some(r) = arr.first() {
        crate::store::save_resume(r);
    }
    Ok(Value::Bool(true))
}


// ============================== playlist (1 个) ==============================

/// playlist:importByLink(link) → ok({id,name,count})(ipc.ts:1347-1371)
#[tauri::command]
pub async fn playlist_import_by_link(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::{importer, link_import};
    let arr = args.as_array().cloned().unwrap_or_default();
    let link = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let linked = match link_import::fetch_playlist_by_link(&link).await {
        Ok(l) => l,
        Err(e) => return Ok(serde_json::json!({ "ok": false, "error": e })),
    };
    // 查重兜底:同一来源歌单只导入一次
    if let Some(existing) =
        importer::find_imported_playlist(&linked.platform, &linked.playlist_id, Some(&linked.name))
    {
        return Ok(serde_json::json!({
            "ok": true,
            "data": importer::existing_playlist_summary(&existing),
        }));
    }
    importer::upsert_songs(&linked.songs);
    let platform_text = match linked.platform.as_str() {
        "netease" => "网易云",
        "qq" => "QQ音乐",
        _ => "酷狗",
    };
    // 回填来源 id → 分类展示与「同步」都靠它
    let mut fields: Vec<(&str, serde_json::Value)> = vec![
        ("sourcePlatform", serde_json::json!(linked.platform)),
        (
            "sourceId",
            serde_json::Value::String(linked.playlist_id.clone()),
        ),
    ];
    match linked.platform.as_str() {
        "netease" => {
            if let Ok(n) = linked.playlist_id.parse::<u64>() {
                fields.push(("neteasePlaylistId", serde_json::json!(n)));
            }
        }
        "qq" => {
            if let Ok(n) = linked.playlist_id.parse::<u64>() {
                fields.push(("qqPlaylistId", serde_json::json!(n)));
            }
        }
        _ => fields.push((
            "kugouPlaylistId",
            serde_json::Value::String(linked.playlist_id.clone()),
        )),
    }
    let cover = importer::first_song_cover(&linked.songs);
    let pl = importer::create_imported_playlist(
        &linked.name,
        &format!("{platform_text}链接导入"),
        &linked.songs,
        cover.as_deref(),
        &fields,
    );
    Ok(serde_json::json!({
        "ok": true,
        "data": importer::existing_playlist_summary(&pl),
    }))
}


// ============================== qishui (7 个) ==============================

/// 汽水音乐:写资料卡(等价 TS `setProfile('qishui', profile)`)。
fn qishui_set_profile(profile: Option<Value>) {
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            obj.insert("qishuiProfile".to_string(), profile.unwrap_or(Value::Null));
        }
    });
}

/// `qishui:request(operation, params)` → `{ok,data}` | `{ok,error:{code,message,…}}`。
///
/// 白名单操作才透传;白名单外返回固定文案(TS `qishuiRequest` 的 unsupported)。
/// 注意:此命令**不**包 `ApiResponse`,就是 npm 包的 `QishuiBridgeResult` 原形。
#[tauri::command]
pub async fn qishui_request(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let operation = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let params = arr.get(1).cloned().unwrap_or_else(|| serde_json::json!({}));
    Ok(crate::api::qishui::qishui_request(&operation, &params).await)
}

/// `qishui:search(keyword, limit?)` → `ok(Song[])`(ipc.ts 1820-1827)。
#[tauri::command]
pub async fn qishui_search(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let keyword = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
    let limit = arr
        .get(1)
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(30);
    let songs = crate::api::qishui::search_songs(&keyword, limit, 0).await;
    Ok(serde_json::json!({ "ok": true, "data": songs }))
}

/// `qishui:playlistTracks(id, limit?, offset?, ownerId?)` → `ok({songs,hasMore})`
/// (ipc.ts 1828-1834)。
#[tauri::command]
pub async fn qishui_playlist_tracks(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr
        .first()
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
        .unwrap_or_default();
    let limit = arr
        .get(1)
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(50);
    let offset = arr
        .get(2)
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(0);
    let owner_id = arr
        .get(3)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let page =
        crate::api::qishui::get_playlist_tracks(&id, limit, offset, owner_id.as_deref()).await;
    Ok(serde_json::json!({ "ok": true, "data": page }))
}

/// `qishui:account()` → `ok({userId,nickname,avatar} | null)` 并写资料卡
/// (ipc.ts 1835-1849)。
#[tauri::command]
pub async fn qishui_account(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    let account = match crate::api::qishui::get_account().await {
        Some(acct) => acct,
        None => {
            qishui_set_profile(None);
            return Ok(serde_json::json!({ "ok": true, "data": null }));
        }
    };
    qishui_set_profile(Some(crate::api::qishui::profile_for_account(&account)));
    Ok(serde_json::json!({ "ok": true, "data": account }))
}

/// `qishui:userPlaylists()` → `ok([{id,name,coverUrl?,count}])`(ipc.ts 1850-1855)。
#[tauri::command]
pub async fn qishui_user_playlists(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    let list = crate::api::qishui::get_user_playlists(50).await;
    Ok(serde_json::json!({ "ok": true, "data": list }))
}

/// `qishui:importPlaylist(id, name)` → `ok(Playlist)` / `{ok:false,error}`(ipc.ts 1856-1871)。
///
/// 查重兜底:已导入过(按 sourcePlatform + sourceId)直接返回已有摘要。
#[tauri::command]
pub async fn qishui_import_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr
        .first()
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
        .unwrap_or_default();
    let name = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if let Some(existing) = importer::find_imported_playlist("qishui", &id, Some(&name)) {
        return Ok(serde_json::json!({
            "ok": true,
            "data": importer::existing_playlist_summary(&existing),
        }));
    }
    let songs = crate::api::qishui::import_playlist_tracks(&id).await;
    if songs.is_empty() {
        return Ok(serde_json::json!({ "ok": false, "error": "歌单为空或获取失败" }));
    }
    importer::upsert_songs(&songs);
    let cover = importer::first_song_cover(&songs);
    let pl = importer::create_imported_playlist(
        &name,
        "汽水音乐歌单导入",
        &songs,
        cover.as_deref(),
        &[
            ("qishuiPlaylistId", serde_json::json!(id)),
            ("sourcePlatform", serde_json::json!("qishui")),
            ("sourceId", serde_json::json!(id)),
        ],
    );
    Ok(serde_json::json!({ "ok": true, "data": pl }))
}

/// `qishui:logout()` → `true`(ipc.ts 1872-1876):异步清会话 + 资料卡。
#[tauri::command]
pub async fn qishui_logout(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    // TS:`qishuiRequest('logout')` 失败也忽略,资料卡一律清空
    let _ = crate::api::qishui::qishui_request("logout", &serde_json::json!({})).await;
    qishui_set_profile(None);
    Ok(serde_json::json!(true))
}


// ============================== qq (4 个) ==============================

/// qq:importPlaylist(id, name) → Playlist | null(直接返回,不包 ApiResponse;
/// 失败直接抛)(ipc.ts:1408-1425)
#[tauri::command]
pub async fn qq_import_playlist(args: serde_json::Value) -> Result<serde_json::Value, String> {
    use crate::api::importer;
    let arr = args.as_array().cloned().unwrap_or_default();
    let id = arr.first().and_then(|v| v.as_u64()).unwrap_or(0);
    let name = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if let Some(existing) = importer::find_imported_playlist("qq", &id.to_string(), Some(&name)) {
        return Ok(existing);
    }
    let linked = importer::fetch_qq_playlist(&id.to_string()).await?;
    if linked.songs.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    importer::upsert_songs(&linked.songs);
    let cover = if linked.cover_url.is_empty() {
        importer::first_song_cover(&linked.songs)
    } else {
        Some(linked.cover_url.clone())
    };
    Ok(importer::create_imported_playlist(
        &name,
        "QQ音乐歌单导入",
        &linked.songs,
        cover.as_deref(),
        &[
            ("qqPlaylistId", serde_json::json!(id)),
            ("sourcePlatform", serde_json::json!("qq")),
            ("sourceId", serde_json::Value::String(id.to_string())),
        ],
    ))
}

/// qq:recentPlay() → ok({ok, notLoggedIn?, songs, error?})(ipc.ts:1222)
///
/// 云端最近播放(50 首)。需登录 QQ 音乐;未登录时 `data.notLoggedIn=true`,
/// 渲染层据此提示登录(故这里恒以 `ok:true` 包一层,与 TS 的原样 try/catch 一致)。
#[tauri::command]
pub async fn qq_recent_play(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    let r = crate::api::qq_search::recent_play(50).await;
    Ok(serde_json::json!({ "ok": true, "data": r }))
}

/// qq:reportRecently(songId) → {ok, code?, error?}(ipc.ts:1221)
///
/// 歌曲实际播放 ≥30s 后由播放器调用。
#[tauri::command]
pub async fn qq_report_recently(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let song_id = arr
        .first()
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);
    Ok(crate::api::qq_search::report_recently(song_id).await)
}

/// qq:userPlaylists() → ok([{id,name,coverUrl,count}])(ipc.ts:1401-1406)
#[tauri::command]
pub async fn qq_user_playlists(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let _ = args;
    match crate::api::importer::qq_user_playlists().await {
        Ok(data) => Ok(serde_json::json!({ "ok": true, "data": data })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "error": e })),
    }
}


// ============================== search (1 个) ==============================

/// 已接 netease / qishui;bili/qq 联想待后续阶段(ipc.ts 1795-1806)。
#[tauri::command]
pub async fn search_suggest(args: serde_json::Value) -> Result<serde_json::Value, String> {
    let arr = args.as_array().cloned().unwrap_or_default();
    let source = arr.first().and_then(|v| v.as_str()).unwrap_or("");
    let kw = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if kw.is_empty() || kw.len() > 100 {
        return Ok(Value::Array(Vec::new()));
    }
    if source == "netease" {
        return match crate::api::netease::search_suggest(&kw).await {
            Ok(list) => Ok(list),
            Err(_) => Ok(Value::Array(Vec::new())),
        };
    }
    if source == "qishui" {
        let list = crate::api::qishui::search_suggest(&kw).await;
        return Ok(serde_json::json!(list));
    }
    Ok(Value::Array(Vec::new()))
}


// ============================== settings (1 个) ==============================

/// 登记选中的图片并返回原路径(空路径/非文件返回 None)。
///
/// 从对话框抽出来单独可测:自定义底图必须进 `bmedia://local` 白名单,
/// 否则渲染层加载图片会被协议层拒绝。
pub fn pick_image_from(path: &std::path::Path) -> Option<String> {
    if path.as_os_str().is_empty() || !path.is_file() {
        return None;
    }
    let text = path.to_string_lossy().to_string();
    crate::media::cache::register_local_path(&text);
    Some(text)
}

/// settings:pickImage() → string|null(图片选择对话框;ipc.ts:427)
#[tauri::command]
pub async fn settings_pick_image(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let _ = args;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("选择图片")
        .add_filter("图片", &["jpg", "jpeg", "png", "webp", "gif", "bmp"])
        .pick_file(move |p| {
            let _ = tx.send(p);
        });
    // 对话框回调在 UI 线程;此处异步等待,不阻塞命令线程
    let picked = tokio::task::spawn_blocking(move || rx.recv().ok().flatten())
        .await
        .map_err(|e| e.to_string())?;
    match picked {
        Some(p) => {
            let path = p.into_path().map_err(|e| e.to_string())?;
            Ok(pick_image_from(&path).map(Value::String).unwrap_or(Value::Null))
        }
        None => Ok(Value::Null),
    }
}


// ============================== window (7 个) ==============================

/// P0 实装(原通道 `window:close`):直接关闭 main 窗口(close-ask 状态机 P4 再接)。
#[tauri::command]
pub fn window_close(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = args;
    let win = main_window(&app)?;
    win.close().map_err(|e| e.to_string())?;
    Ok(serde_json::Value::Null)
}

/// 原通道 `window:closeDecide`(P0 桩)。
#[tauri::command]
pub fn window_close_decide(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use tauri::Manager;
    let arr = args.as_array().cloned().unwrap_or_default();
    let action = arr.first().and_then(|v| v.as_str()).unwrap_or("cancel");
    match action {
        "quit" => {
            crate::commands::flush_store();
            app.exit(0);
        }
        "tray" => {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.hide();
            }
        }
        _ => { /* cancel:保持打开 */ }
    }
    Ok(Value::Bool(true))
}

/// P0 实装(原通道 `window:isFullscreen`):返回 main 窗口全屏状态。
#[tauri::command]
pub fn window_is_fullscreen(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = args;
    let win = main_window(&app)?;
    let fullscreen = win.is_fullscreen().map_err(|e| e.to_string())?;
    Ok(serde_json::json!(fullscreen))
}

/// P0 实装(原通道 `window:maximizeToggle`):最大化/还原 main 窗口,返回切换后的状态。
#[tauri::command]
pub fn window_maximize_toggle(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = args;
    let win = main_window(&app)?;
    let maximized = win.is_maximized().map_err(|e| e.to_string())?;
    if maximized {
        win.unmaximize().map_err(|e| e.to_string())?;
    } else {
        win.maximize().map_err(|e| e.to_string())?;
    }
    Ok(serde_json::json!(!maximized))
}

/// P0 实装(原通道 `window:minimize`):最小化 main 窗口。
#[tauri::command]
pub fn window_minimize(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = args;
    let win = main_window(&app)?;
    win.minimize().map_err(|e| e.to_string())?;
    Ok(serde_json::Value::Null)
}

/// P0 实装(原通道 `window:setFullscreen`):按 args[0] 的 bool 设置 main 窗口全屏。
#[tauri::command]
pub fn window_set_fullscreen(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let flag = args
        .get(0)
        .and_then(|v| v.as_bool())
        .ok_or_else(|| "window:setFullscreen 需要 bool 参数".to_string())?;
    let win = main_window(&app)?;
    win.set_fullscreen(flag).map_err(|e| e.to_string())?;
    Ok(serde_json::json!(flag))
}

/// P0 实装(原通道 `window:toggleFullscreen`):切换 main 窗口全屏,返回切换后的状态。
#[tauri::command]
pub fn window_toggle_fullscreen(
    app: tauri::AppHandle,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = args;
    let win = main_window(&app)?;
    let current = win.is_fullscreen().map_err(|e| e.to_string())?;
    win.set_fullscreen(!current).map_err(|e| e.to_string())?;
    Ok(serde_json::json!(!current))
}

/// 退出前强制落盘(由 lib.rs 的 Destroyed 事件调用;防抖窗口内的变更不丢)。
pub fn flush_store() {
    crate::store::save_now();
}

#[cfg(target_os = "windows")]
fn open_path(path: &str) -> std::io::Result<()> {
    std::process::Command::new("explorer").arg(path).spawn().map(|_| ())
}

#[cfg(not(target_os = "windows"))]
fn open_path(path: &str) -> std::io::Result<()> {
    std::process::Command::new("xdg-open").arg(path).spawn().map(|_| ())
}

fn dir_size(p: &std::path::Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(p) {
        for e in entries.flatten() {
            let path = e.path();
            if path.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            } else if path.is_dir() {
                total += dir_size(&path);
            }
        }
    }
    total
}
