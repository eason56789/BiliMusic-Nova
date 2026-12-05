//! 网易云目录类接口真机联调测试(匿名访问):
//! playlist_songs / playlist_meta / personalized / artist_songs / artist_detail / song_detail。
//!
//! 对应 TS 源:src/main/api/netease.ts 的 getPlaylistDetail(WithMeta) /
//! getPlaylistMeta / getPersonalizedPlaylists / getArtistSongs / getArtistDetail /
//! getSongDetail(getSongDetailRaw)。
//!
//! 运行:`cargo test --test netease_catalog`(在 src-tauri/ 下;直连网易云,需网络)。

// importer.rs(api/mod.rs 的子模块)通过 crate::store 读登录态/写歌单;
// 测试二进制没有 tauri 上下文,用同一文件的最小实现满足符号解析。
#[path = "../src/store.rs"]
mod store;
#[path = "../src/api/mod.rs"]
mod api;

use std::sync::Mutex;

/// 网易云 -462 风控(外部因素)探测:命中时跳过依赖它的真机断言。
async fn netease_risk_guard() -> bool { netease::is_risk_control_active().await }

use api::netease;
use serde_json::Value;

/// netease 的 cookie 状态是进程级全局,串行化所有联调用例
/// (与 netease_duipai.rs 同款,避免用例间指纹 cookie 重建)。
static STATE_LOCK: Mutex<()> = Mutex::new(());

fn code_of(json: &Value) -> i64 {
    json.get("code").and_then(Value::as_i64).unwrap_or(0)
}

/// 云音乐热歌榜(公开榜单,匿名可读;playlist/detail 返回的实际名称是「热歌榜」)。
const HOT_CHART_ID: u64 = 3778678;
/// 热歌榜歌单在 /api/v6/playlist/detail 里的实际名称。
const HOT_CHART_NAME: &str = "热歌榜";
/// 周杰伦(网易云歌手 id)。
const JAY_ARTIST_ID: u64 = 6452;
/// Beyond《海阔天空》。
const HAI_KUO_TIAN_KONG_ID: u64 = 347230;

#[tokio::test]
async fn live_playlist_songs_hot_chart() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = netease::playlist_songs(HOT_CHART_ID)
        .await
        .expect("playlist_songs request failed");
    let name = json.get("name").and_then(Value::as_str).unwrap_or("");
    assert_eq!(name, HOT_CHART_NAME, "playlist name mismatch: {json}");
    assert!(
        !json
            .get("coverUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty(),
        "coverUrl missing"
    );
    let songs = json
        .get("songs")
        .and_then(Value::as_array)
        .expect("songs array missing");
    assert!(!songs.is_empty(), "hot chart must have songs");
    let first = &songs[0];
    assert!(first.get("id").and_then(Value::as_u64).unwrap_or(0) > 0, "first song id missing");
    assert!(
        !first.get("name").and_then(Value::as_str).unwrap_or("").is_empty(),
        "first song name missing"
    );
    println!(
        "live_playlist_songs_hot_chart: name={name} songs={} first={}",
        songs.len(),
        first.get("name").and_then(Value::as_str).unwrap_or("")
    );
}

#[tokio::test]
async fn live_playlist_meta_hot_chart() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = netease::playlist_meta(HOT_CHART_ID)
        .await
        .expect("playlist_meta request failed");
    assert_eq!(code_of(&json), 200, "playlist_meta code != 200: {json}");
    let name = json
        .pointer("/playlist/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert_eq!(name, HOT_CHART_NAME, "meta playlist name mismatch");
    let play_count = json
        .pointer("/playlist/playCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(play_count > 0, "playCount missing");
    println!("live_playlist_meta_hot_chart: playCount={play_count}");
}

#[tokio::test]
async fn live_personalized() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = netease::personalized()
        .await
        .expect("personalized request failed");
    assert_eq!(code_of(&json), 200, "personalized code != 200: {json}");
    let list = json
        .get("result")
        .and_then(Value::as_array)
        .expect("result array missing");
    assert!(!list.is_empty(), "personalized result must be non-empty");
    let first_name = list[0].get("name").and_then(Value::as_str).unwrap_or("");
    assert!(!first_name.is_empty(), "first playlist name missing");
    println!("live_personalized: count={} first={first_name}", list.len());
}

#[tokio::test]
async fn live_artist_songs_jay() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = netease::artist_songs(JAY_ARTIST_ID, 0, 50)
        .await
        .expect("artist_songs request failed");
    assert_eq!(code_of(&json), 200, "artist_songs code != 200: {json}");
    let songs = json
        .get("songs")
        .and_then(Value::as_array)
        .expect("songs array missing");
    assert!(!songs.is_empty(), "artist top songs must be non-empty");
    println!("live_artist_songs_jay: songs={}", songs.len());
}

#[tokio::test]
async fn live_artist_detail_jay() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = netease::artist_detail(JAY_ARTIST_ID)
        .await
        .expect("artist_detail request failed");
    assert_eq!(code_of(&json), 200, "artist_detail code != 200: {json}");
    let name = json
        .pointer("/artist/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert_eq!(name, "周杰伦", "artist name mismatch: {json}");
    let music_size = json
        .pointer("/artist/musicSize")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(music_size > 0, "musicSize missing");
    // 粉丝数 best-effort 注入(拿不到不影响主流程,与 TS 一致)
    let fans = json.pointer("/artist/fansCount").and_then(Value::as_i64);
    println!("live_artist_detail_jay: musicSize={music_size} fansCount={fans:?}");
}

#[tokio::test]
async fn live_song_detail_hai_kuo_tian_kong() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = netease::song_detail(&[HAI_KUO_TIAN_KONG_ID])
        .await
        .expect("song_detail request failed");
    assert_eq!(code_of(&json), 200, "song_detail code != 200: {json}");
    let songs = json
        .get("songs")
        .and_then(Value::as_array)
        .expect("songs array missing");
    assert_eq!(songs.len(), 1, "expected exactly 1 song");
    assert_eq!(
        songs[0].get("id").and_then(Value::as_u64),
        Some(HAI_KUO_TIAN_KONG_ID)
    );
    let name = songs[0].get("name").and_then(Value::as_str).unwrap_or("");
    assert_eq!(name, "海阔天空", "song name mismatch");
    println!("live_song_detail_hai_kuo_tian_kong: name={name}");
}
