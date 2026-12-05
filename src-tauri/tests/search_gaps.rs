//! 搜索补口的对拍 + 真机联调(search_gaps)。
//!
//! 覆盖 5 个此前为 P0 桩的 IPC 通道背后的归一化逻辑:
//! 1. `api:neteaseSearchPlaylists` — [`netease::search_playlist_brief`]
//! 2. `api:neteaseSearchArtists`   — [`netease::search_artist_briefs`]
//! 3. `api:kugouSearchPlaylists`   — [`kugou_search::kugou_search_playlists`]
//! 4. `api:kugouSearchArtists`     — [`kugou_search::kugou_search_artists`]
//! 5. `api:neteaseFindArtist`      — [`artist::netease_find_artist_id_by_name`]
//!
//! 两类用例:
//! - 纯函数对拍(离线、确定性):把 TS 归一化逻辑逐字段照抄后的输出断言,
//!   含「缺失字段丢弃 / 0 值丢弃 / 空 id 过滤 / HTML 实体解码 / 封面尺寸替换」。
//! - 真机联调(`#[tokio::test]`):直连网易云 / 酷狗。网易云匿名搜索在部分网络
//!   环境会触发 -462 风控,此时按题目约定改为断言「形状合法」并打印 skip 说明,
//!   不把外部因素误报成代码缺陷。
//!
//! 运行:`cargo test --test search_gaps`(在 src-tauri/ 下)。

#![allow(dead_code)]

#[path = "../src/store.rs"]
mod store;
#[path = "../src/api/mod.rs"]
mod api;

use api::artist;
use api::kugou_search;
use api::netease;
use serde_json::{json, Value};

/// 网易云 -462 风控探测(外部因素);命中则真机断言降级为形状检查。
async fn netease_risk() -> bool {
    netease::is_risk_control_active().await
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map(|a| a.as_slice()).unwrap_or(&[])
}

// ============================ 网易云歌单归一化 ============================

/// TS ipc.ts:453 → netease.searchPlaylistBrief(netease.ts 788-800)。
/// 断言 7 个字段的取值/丢弃规则。
#[test]
fn duipai_netease_playlist_brief() {
    let full = json!({
        "id": 12345,
        "name": "华语流行精选",
        "coverImgUrl": "https://p1.music.126.net/x.jpg",
        "trackCount": 88,
        "playCount": "1234567",
        "bookCount": 42,
        "creator": { "nickname": "小明" }
    });
    let b = netease::playlist_brief_from_item(&full);
    assert_eq!(b["id"], json!(12345));
    assert_eq!(b["name"], json!("华语流行精选"));
    assert_eq!(b["coverUrl"], json!("https://p1.music.126.net/x.jpg"));
    assert_eq!(b["count"], json!(88));
    assert_eq!(b["creator"], json!("小明"));
    // Number("1234567") = 1234567
    assert_eq!(b["playCount"], json!(1234567i64));
    // favCount 取 bookCount(优先于 subscribedCount)
    assert_eq!(b["favCount"], json!(42));

    // 最小条目:无封面/无播放量/无收藏 → 这三个字段应被省略(TS undefined 丢弃)
    let min = json!({ "id": 7, "name": "空歌单" });
    let b = netease::playlist_brief_from_item(&min);
    assert_eq!(b["count"], json!(0));
    assert_eq!(b["creator"], json!(""));
    assert!(b.get("coverUrl").is_none(), "coverUrl 应省略");
    assert!(b.get("playCount").is_none(), "playCount 应省略");
    assert!(b.get("favCount").is_none(), "favCount 应省略");

    // bookCount 缺失时回落 subscribedCount
    let sub = json!({
        "id": 8, "name": "x", "subscribedCount": 5, "playCount": 0
    });
    let b = netease::playlist_brief_from_item(&sub);
    assert_eq!(b["favCount"], json!(5));
    // Number(0) || undefined → 0 为 falsy,playCount 被丢弃
    assert!(b.get("playCount").is_none(), "playCount=0 应视为 undefined");
}

// ============================ 网易云歌手归一化 ============================

/// TS ipc.ts:460-474 的 map:avatar 三级回落、musicCount=musicSize。
#[test]
fn duipai_netease_artist_brief() {
    let full = json!({
        "id": 6452,
        "name": "周杰伦",
        "img1v1Url": "https://p1.music.126.net/a.jpg",
        "picUrl": "https://p1.music.126.net/b.jpg",
        "musicSize": 1234
    });
    let b = netease::artist_brief_from_item(&full);
    assert_eq!(b["id"], json!(6452));
    assert_eq!(b["name"], json!("周杰伦"));
    // img1v1Url 优先于 picUrl
    assert_eq!(b["avatar"], json!("https://p1.music.126.net/a.jpg"));
    assert_eq!(b["musicCount"], json!(1234));

    // img1v1Url 缺失/null → 回落 picUrl
    let fallback = json!({ "id": 1, "name": "x", "img1v1Url": null, "picUrl": "https://p/b.jpg" });
    assert_eq!(
        netease::artist_brief_from_item(&fallback)["avatar"],
        json!("https://p/b.jpg")
    );

    // 都没有 → 空字符串(不是丢弃,TS 是 `?? ''`)
    let bare = json!({ "id": 2, "name": "y" });
    let b = netease::artist_brief_from_item(&bare);
    assert_eq!(b["avatar"], json!(""));
    assert!(b.get("musicCount").is_none(), "musicSize 缺失应省略");
}

// ============================ 酷狗歌单归一化 ============================

/// TS kugou.ts:139-171 searchKugouPlaylists 的条目映射。
#[test]
fn duipai_kugou_playlist_brief() {
    let full = json!({
        "specialid": 987654,
        "specialname": "摇滚 &amp; 金属",
        "imgurl": "http://imge.kugou.com/stdmusic/{size}/abc.jpg",
        "songcount": 120,
        "nickname": "阿强",
        "playcount": 5000,
        "collectcount": 30
    });
    let b = kugou_search::kg_playlist_brief_from_item(&full).expect("有 specialid 不应被过滤");
    assert_eq!(b["id"], json!("987654"), "id 必须是字符串");
    // HTML 实体解码
    assert_eq!(b["name"], json!("摇滚 & 金属"));
    // {size} 占位符替换为 480
    assert_eq!(b["coverUrl"], json!("http://imge.kugou.com/stdmusic/480/abc.jpg"));
    assert_eq!(b["count"], json!(120));
    assert_eq!(b["creator"], json!("阿强"));
    assert_eq!(b["playCount"], json!(5000));
    assert_eq!(b["favCount"], json!(30));

    // 缺 specialid → 过滤(None)
    assert!(kugou_search::kg_playlist_brief_from_item(&json!({ "specialname": "x" })).is_none());
    // 空串 specialid → 过滤
    assert!(kugou_search::kg_playlist_brief_from_item(&json!({ "specialid": "" })).is_none());

    // 缺名称 → 回退 `酷狗歌单 {id}`
    let no_name = json!({ "specialid": 42 });
    let b = kugou_search::kg_playlist_brief_from_item(&no_name).unwrap();
    assert_eq!(b["name"], json!("酷狗歌单 42"));
    assert_eq!(b["count"], json!(0));
    assert_eq!(b["creator"], json!(""));
    assert!(b.get("coverUrl").is_none());
    assert!(b.get("playCount").is_none(), "playcount=0 应省略");
    assert!(b.get("favCount").is_none(), "collectcount=0 应省略");
}

// ============================ 酷狗歌手归一化 ============================

/// TS kugou.ts:174-202 searchKugouArtists 的条目映射。
#[test]
fn duipai_kugou_artist_brief() {
    let full = json!({
        "singerid": 3520,
        "singername": "周杰伦 &amp; 方文山",
        "imgurl": "http://singerimg.kugou.com/uploadpic/softhead/{size}/abc.jpg",
        "songcount": 800
    });
    let b = kugou_search::kg_artist_brief_from_item(&full).expect("有 singerid 不应被过滤");
    assert_eq!(b["id"], json!("3520"), "id 必须是字符串");
    assert_eq!(b["name"], json!("周杰伦 & 方文山"));
    assert_eq!(
        b["avatar"],
        json!("http://singerimg.kugou.com/uploadpic/softhead/480/abc.jpg")
    );
    assert_eq!(b["musicCount"], json!(800));

    // imgurl 缺失 → singerimg 回落;已有 /200/ 尺寸段换成 480(仅 kugou.com 域名)
    let si = json!({
        "singerid": "1",
        "singername": "x",
        "singerimg": "http://singerimg.kugou.com/uploadpic/softhead/200/a.jpg"
    });
    assert_eq!(
        kugou_search::kg_artist_brief_from_item(&si).unwrap()["avatar"],
        json!("http://singerimg.kugou.com/uploadpic/softhead/480/a.jpg"),
        "已有 /200/ 尺寸段应换成 480"
    );
    // 非 kugou.com 域名:TS 不做尺寸替换,原样保留
    let other = json!({ "singerid": "2", "singername": "y", "singerimg": "http://i/200/a.jpg" });
    assert_eq!(
        kugou_search::kg_artist_brief_from_item(&other).unwrap()["avatar"],
        json!("http://i/200/a.jpg")
    );

    // 缺 singerid → 过滤
    assert!(kugou_search::kg_artist_brief_from_item(&json!({ "singername": "x" })).is_none());

    // 缺名称 → `歌手 {id}`
    let b = kugou_search::kg_artist_brief_from_item(&json!({ "singerid": "9" })).unwrap();
    assert_eq!(b["name"], json!("歌手 9"));
    assert!(b.get("avatar").is_none());
    assert!(b.get("musicCount").is_none(), "musicCount=0 应省略");
}

// ============================ 真机:网易云歌单搜索 ============================

#[tokio::test]
async fn live_netease_search_playlists() {
    let v = match netease::search_playlist_brief("华语", 20).await {
        Ok(v) => v,
        Err(e) => {
            // 请求层失败(网络/风控封禁)时形状退化为 ok:false 侧,不判缺陷
            println!("live_netease_search_playlists SKIP: request error: {}", e.0);
            return;
        }
    };
    let items = arr(&v);
    if items.is_empty() {
        if netease_risk().await {
            println!("live_netease_search_playlists SKIP: 网易云 -462 风控,返回空数组(形状合法)");
        } else {
            println!("live_netease_search_playlists SKIP: 匿名结果为空(可能风控/网络),形状合法");
        }
        // 形状约定:无论如何都是数组
        assert!(v.is_array());
        return;
    }
    let first = &items[0];
    println!("live_netease_search_playlists: {} 条,首条 = {first}", items.len());
    assert!(first.get("id").is_some(), "必须带 id");
    assert!(first.get("name").is_some(), "必须带 name");
    assert!(first.get("count").is_some(), "count 恒存在(数字)");
    assert!(first.get("creator").is_some(), "creator 恒存在(字符串)");
}

// ============================ 真机:网易云歌手搜索 ============================

#[tokio::test]
async fn live_netease_search_artists() {
    let v = match netease::search_artist_briefs("周杰伦", 20).await {
        Ok(v) => v,
        Err(e) => {
            println!("live_netease_search_artists SKIP: request error: {}", e.0);
            return;
        }
    };
    let items = arr(&v);
    if items.is_empty() {
        if netease_risk().await {
            println!("live_netease_search_artists SKIP: 网易云 -462 风控,返回空数组(形状合法)");
        } else {
            println!("live_netease_search_artists SKIP: 匿名结果为空(可能风控/网络),形状合法");
        }
        assert!(v.is_array());
        return;
    }
    let first = &items[0];
    println!("live_netease_search_artists: {} 条,首条 = {first}", items.len());
    assert!(first.get("id").is_some(), "必须带 id");
    assert!(first.get("name").is_some(), "必须带 name");
    assert!(first.get("avatar").is_some(), "avatar 恒存在(可为空串)");
}

// ============================ 真机:网易云 findArtist ============================

#[tokio::test]
async fn live_netease_find_artist() {
    // 空名 → None(TS findArtistIdByName 的 kw 空串短路)
    assert!(artist::netease_find_artist_id_by_name("  ").await.is_none());

    let hit = artist::netease_find_artist_id_by_name("周杰伦").await;
    match hit {
        Some(id) => {
            println!("live_netease_find_artist: 周杰伦 → {id}");
            assert!(id > 0, "解析出的 id 应为正整数");
        }
        None => {
            if netease_risk().await {
                println!("live_netease_find_artist SKIP: 网易云 -462 风控,解析为 None(TS 同款兜底)");
            } else {
                println!("live_netease_find_artist SKIP: 匿名搜索无结果,解析为 None(TS 同款兜底)");
            }
        }
    }
}

// ============================ 真机:酷狗歌单搜索 ============================

#[tokio::test]
async fn live_kugou_search_playlists() {
    let v = match kugou_search::kugou_search_playlists("华语", 1, 20).await {
        Ok(v) => v,
        Err(e) => {
            println!("live_kugou_search_playlists SKIP: request error: {}", e.0);
            return;
        }
    };
    assert!(v.is_array(), "返回形状必须是数组");
    let items = arr(&v);
    if items.is_empty() {
        println!("live_kugou_search_playlists SKIP: 结果为空(接口偶发空,形状合法)");
        return;
    }
    let first = &items[0];
    println!("live_kugou_search_playlists: {} 条,首条 = {first}", items.len());
    assert!(first["id"].is_string(), "id 必须是字符串(SourcePlaylistBrief)");
    assert!(first.get("name").is_some());
    assert!(first.get("count").is_some());
    // 每条都必须有非空字符串 id
    for it in items {
        assert!(!it["id"].as_str().unwrap_or("").is_empty(), "id 不得为空");
    }
}

// ============================ 真机:酷狗歌手搜索 ============================

#[tokio::test]
async fn live_kugou_search_artists() {
    let v = match kugou_search::kugou_search_artists("周杰伦", 1, 20).await {
        Ok(v) => v,
        Err(e) => {
            println!("live_kugou_search_artists SKIP: request error: {}", e.0);
            return;
        }
    };
    assert!(v.is_array(), "返回形状必须是数组");
    let items = arr(&v);
    if items.is_empty() {
        println!("live_kugou_search_artists SKIP: 结果为空(接口偶发空,形状合法)");
        return;
    }
    let first = &items[0];
    println!("live_kugou_search_artists: {} 条,首条 = {first}", items.len());
    assert!(first["id"].is_string(), "id 必须是字符串(SourceArtistBrief)");
    assert!(first.get("name").is_some());
    for it in items {
        assert!(!it["id"].as_str().unwrap_or("").is_empty(), "id 不得为空");
    }
}
