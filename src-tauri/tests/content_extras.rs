//! 内容类特性三件套的真机联调测试(charts / song_hot / wiki):
//!
//! - chart_catalog("netease"/"bilibili"/"kugou"):目录形状(platform/label/groups)、
//!   每组 charts 带 id/name;
//! - chart_songs:用目录里取到的榜单 id 拉曲目,songs 非空且缺榜名时被目录回填;
//! - song_hot:《海阔天空》跨平台热度聚合,至少一个平台命中;
//! - get_song_wiki:同一首歌的网易云百科,曲风或艺人资料至少一项非空。
//!
//! 端点均匿名可达(Electron 端已在真机验证);直连网易云/酷狗/B站,需网络。
//! 对应 TS 源:src/main/ipc.ts api:chartCatalog/api:chartSongs/api:songHot/api:songWiki,
//! src/main/api/songHot.ts / neteaseWiki.ts / netease.ts·bilibili.ts·kugou.ts 榜单段。
//!
//! 运行:`cargo test --test content_extras`(在 src-tauri/ 下)。

#![allow(dead_code)]

// 模块以 crate 根兄弟模块形式引入(与 qq_kg_search.rs 同款)——
// 各 api 模块内部用 `super::xxx` 相对引用,-lib 内挂到 crate::api 下同样成立。

use std::sync::Mutex;

/// 网易云 -462 风控(外部因素)探测:命中时跳过依赖它的真机断言。
async fn netease_risk_guard() -> bool { netease::is_risk_control_active().await }

use bilimusic_lib::api::{bilibili, charts, kugou_search, matching, netease, qq_search, song_hot, wiki};

use serde_json::Value;

/// netease 的 cookie 状态是进程级全局,串行化所有联调用例
/// (与 netease_catalog.rs 同款)。
static STATE_LOCK: Mutex<()> = Mutex::new(());

/// Beyond《海阔天空》(网易云 id 347230)。
const TEST_SONG: &str = r#"{
    "id": "ne-347230",
    "source": "NETEASE",
    "neteaseId": 347230,
    "title": "海阔天空",
    "artist": "Beyond",
    "duration": 326
}"#;

/// 目录形状断言:platform/label/groups 每组带 name + charts(id/name 非空)。
fn assert_catalog_shape(platform: &str, cat: &Value) {
    assert_eq!(
        cat.get("platform").and_then(Value::as_str),
        Some(platform),
        "platform field mismatch: {cat}"
    );
    let label = cat
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(!label.is_empty(), "label missing for {platform}: {cat}");
    assert!(
        cat.get("error").is_none(),
        "catalog must not carry error for {platform}: {cat}"
    );
    let groups = cat
        .get("groups")
        .and_then(Value::as_array)
        .expect("groups array missing");
    assert!(!groups.is_empty(), "groups must be non-empty for {platform}");
    for g in groups {
        assert!(g.get("name").is_some(), "group name field missing: {g}");
        let charts = g
            .get("charts")
            .and_then(Value::as_array)
            .expect("charts array missing in group");
        assert!(!charts.is_empty(), "charts must be non-empty: {g}");
        for c in charts {
            let id = c.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
            assert!(!id.is_empty(), "chart id missing: {c}");
            assert!(!name.is_empty(), "chart name missing: {c}");
        }
    }
}

/// 从目录取第一个榜单 id。
fn first_chart_id(cat: &Value) -> String {
    cat.get("groups")
        .and_then(Value::as_array)
        .and_then(|groups| groups.first())
        .and_then(|g| g.get("charts").and_then(Value::as_array))
        .and_then(|charts| charts.first())
        .and_then(|c| c.get("id").and_then(Value::as_str))
        .expect("catalog must have at least one chart")
        .to_string()
}

#[tokio::test]
async fn live_chart_catalog_shape() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for platform in ["netease", "bilibili", "kugou"] {
        let cat = charts::chart_catalog(platform)
            .await
            .unwrap_or_else(|e| panic!("chart_catalog({platform}) request failed: {e}"));
        assert_catalog_shape(platform, &cat);
    }
}

#[tokio::test]
async fn live_chart_songs_bilibili() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // B站目录是固定表,取音乐综合分区(rid 130)保证条目充足
    let detail = charts::chart_songs("bilibili", "130")
        .await
        .expect("chart_songs(bilibili) request failed");
    assert_eq!(
        detail.get("platform").and_then(Value::as_str),
        Some("bilibili")
    );
    assert_eq!(
        detail.get("name").and_then(Value::as_str),
        Some("音乐综合"),
        "bilibili detail name must come from BILI_RIDS: {detail}"
    );
    let songs = detail
        .get("songs")
        .and_then(Value::as_array)
        .expect("songs array missing");
    assert!(!songs.is_empty(), "bilibili chart must have songs");
    let first = &songs[0];
    let title = first.get("title").and_then(Value::as_str).unwrap_or_default();
    assert!(!title.is_empty(), "first song title missing: {first}");
    assert_eq!(
        first.get("source").and_then(Value::as_str),
        Some("BILIBILI"),
        "song source mismatch: {first}"
    );
    assert!(detail.get("total").is_some(), "total field missing");
}

#[tokio::test]
async fn live_chart_songs_from_catalog() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // netease / kugou:榜单 id 直接取目录第一条(netease 曲目接口自带榜名,
    // kugou 曲目接口不带榜名 → 会被目录缓存回填,断言最终 name 非空)
    for platform in ["netease", "kugou"] {
        let cat = charts::chart_catalog(platform)
            .await
            .unwrap_or_else(|e| panic!("chart_catalog({platform}) failed: {e}"));
        let chart_id = first_chart_id(&cat);
        let detail = charts::chart_songs(platform, &chart_id)
            .await
            .unwrap_or_else(|e| panic!("chart_songs({platform}, {chart_id}) failed: {e}"));
        assert_eq!(
            detail.get("platform").and_then(Value::as_str),
            Some(platform)
        );
        assert_eq!(
            detail.get("id").and_then(Value::as_str),
            Some(chart_id.as_str())
        );
        let name = detail
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            !name.is_empty(),
            "chart name must be present (kugou backfilled from catalog): {detail}"
        );
        let songs = detail
            .get("songs")
            .and_then(Value::as_array)
            .expect("songs array missing");
        assert!(
            !songs.is_empty(),
            "chart {platform}/{chart_id} must have songs"
        );
        let first = &songs[0];
        let title = first.get("title").and_then(Value::as_str).unwrap_or_default();
        assert!(!title.is_empty(), "first song title missing: {first}");
        let source = first.get("source").and_then(Value::as_str).unwrap_or_default();
        let expected_source = if platform == "netease" { "NETEASE" } else { "KUGOU" };
        assert_eq!(source, expected_source, "song source mismatch: {first}");
        let total = detail.get("total").and_then(Value::as_i64).unwrap_or(0);
        assert!(total > 0, "total must be positive: {detail}");
    }
}

#[tokio::test]
async fn live_song_hot_hai_kuo_tian_kong() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let song: Value = serde_json::from_str(TEST_SONG).expect("test song json");
    let result = song_hot::song_hot(&song)
        .await
        .expect("song_hot must not fail");
    let items = result
        .get("items")
        .and_then(Value::as_array)
        .expect("items array missing");
    let errors = result
        .get("errors")
        .and_then(Value::as_array)
        .expect("errors array missing");
    assert!(
        !items.is_empty(),
        "at least one platform must report hot data (errors: {errors:?})"
    );
    for item in items {
        let platform = item.get("platform").and_then(Value::as_str).unwrap_or_default();
        assert!(
            matches!(platform, "kugou" | "qq" | "netease"),
            "unknown platform in items: {item}"
        );
        let metric = item.get("metric").and_then(Value::as_str).unwrap_or_default();
        assert!(
            matches!(metric, "favorite" | "heat"),
            "metric must be favorite|heat: {item}"
        );
        let value = item.get("value").and_then(Value::as_f64).unwrap_or(0.0);
        assert!(value > 0.0, "hot value must be positive: {item}");
        let title = item.get("title").and_then(Value::as_str).unwrap_or_default();
        assert!(!title.is_empty(), "matched title missing: {item}");
    }
    // 酷狗 OwnerCount 是真实收藏数,《海阔天空》收藏量应在百万级
    let kugou = items
        .iter()
        .find(|it| it.get("platform").and_then(Value::as_str) == Some("kugou"));
    if let Some(k) = kugou {
        assert_eq!(
            k.get("metric").and_then(Value::as_str),
            Some("favorite"),
            "kugou must report favorite metric: {k}"
        );
    }
}

#[tokio::test]
async fn live_song_wiki_hai_kuo_tian_kong() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let song: Value = serde_json::from_str(TEST_SONG).expect("test song json");
    let wiki = wiki::get_song_wiki(&song)
        .await
        .expect("get_song_wiki request failed");
    assert_eq!(
        wiki.get("songId").and_then(Value::as_i64),
        Some(347230),
        "songId mismatch: {wiki}"
    );
    // 曲风或艺人资料至少一项非空(接口匿名可达,Electron 端已验证)
    let genres = wiki
        .get("genres")
        .and_then(Value::as_array)
        .expect("genres array missing");
    let artist = wiki.get("artist");
    let has_artist = artist
        .map(|a| !a.get("name").and_then(Value::as_str).unwrap_or("").is_empty())
        .unwrap_or(false);
    assert!(
        !genres.is_empty() || has_artist,
        "wiki must have non-empty genres or artist info: {wiki}"
    );
    // 数组板块形状齐全(可为空,但键必须存在)
    for key in ["tags", "awards", "appearances", "similarSongs", "relatedPlaylists"] {
        assert!(
            wiki.get(key).map(Value::is_array).unwrap_or(false),
            "wiki key {key} must be an array: {wiki}"
        );
    }
}
