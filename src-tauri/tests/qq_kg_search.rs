//! QQ 搜索/评论 + 酷狗搜索/高潮点 移植的对拍 + 真机联调(qq_kg_search)。
//!
//! - 纯函数对拍:QQ 评论富文本剥除(TS stripQqCommentTags,手写等价实现)、
//!   酷狗封面归一(TS normalizeKugouCover)、filename 拆分(TS songFromKugouFileItem)、
//!   高潮段提取(TS climax_info 条件)。
//! - 真机联调:`#[tokio::test]` 直连 u.y.qq.com / songsearch.kugou.com /
//!   mobilecdnbj.kugou.com / m.kugou.com(匿名,中国直连网络可达):
//!   1. qq_search("周杰伦") 非空且每条带 qqMid(songmid 字段);
//!   2. qq_comments(晴天 songmid)返回非空评论数组;
//!   3. kugou_search("周杰伦") 非空;
//!   4. 搜索结果 hash → getSongInfo climax_info → 高潮点非零。
//!
//! 已知行为:QQ 匿名搜索偶发 code 2001 空结果(TS 源码注释同款),歌曲段
//! TS 无重试,测试侧做短延迟重试兜底。
//!
//! 运行:`cargo test --test qq_kg_search`(在 src-tauri/ 下)。

#![allow(dead_code)]

#[path = "../src/api/http.rs"]
mod http;
#[path = "../src/api/qq_search.rs"]
mod qq_search;
#[path = "../src/api/qq_comments.rs"]
mod qq_comments;
#[path = "../src/api/kugou_search.rs"]
mod kugou_search;

use serde_json::Value;
use std::time::Duration;

/// 晴天(周杰伦)—— QQ 匿名搜索"周杰伦"结果中的 songmid,热评池恒有数据。
const QINGTIAN_SONGMID: &str = "0039MnYb0qxYhV";
/// 周杰伦在酷狗的 singerid(singer 搜索实测)。
const JAY_KUGOU_SINGER_ID: &str = "3520";

fn arr(v: &Value) -> &[Value] {
    v.as_array().map(|a| a.as_slice()).unwrap_or(&[])
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// QQ 匿名接口对"突发并发"敏感(实测:同一 query 连续请求即返回 code 2001 空结果,
/// 突发场景 1-2s 恢复;配额场景约每 40s 窗口放行 1-2 个单发请求):
/// cargo 默认并行跑测试,QQ 侧联调用例全部过这道闸串行执行。
static QQ_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 带退避的空结果重试节奏:前两次短间隔(经典瞬时突发),之后改为 20-30s 的
/// 长间隔单发(实测配额窗口 ~40s 放行 1-2 个请求,Node fetch 与 Rust 客户端
/// 行为一致 —— 与 TS 同源,非移植差异)。
fn qq_backoff_ms(attempt: u32) -> u64 {
    const TABLE: [u64; 8] = [400, 2000, 20000, 25000, 30000, 30000, 30000, 30000];
    TABLE[(attempt as usize).min(TABLE.len() - 1)]
}

// ============================ 纯函数对拍 ============================

/// TS stripQqCommentTags(qqmusic.ts 357-365):四条顺序 replace + 空白折叠 + trim。
#[test]
fn duipai_qq_comment_tag_strip() {
    // 无标签原样
    assert_eq!(
        qq_comments::strip_qq_comment_tags("虽然叫晴天，但整个故事都在下雨、"),
        "虽然叫晴天，但整个故事都在下雨、"
    );
    // [em]...[/em] 表情码剥除
    assert_eq!(qq_comments::strip_qq_comment_tags("好听[em]e400824[/em]真的"), "好听真的");
    assert_eq!(qq_comments::strip_qq_comment_tags("[em]e400824[/em]"), "");
    // 大小写不敏感(/i)
    assert_eq!(qq_comments::strip_qq_comment_tags("a[FACE]x[/FACE]b"), "ab");
    // [url=...]...[/url] 剥除
    assert_eq!(
        qq_comments::strip_qq_comment_tags("[url=http://x.com]点击[/url]文本"),
        "文本"
    );
    // 独立标签(≥2 个字母)剥除;单字母标签 TS 正则同样不匹配
    assert_eq!(qq_comments::strip_qq_comment_tags("粗[/em]体"), "粗体");
    assert_eq!(qq_comments::strip_qq_comment_tags("保留[a]这个"), "保留[a]这个");
    // 嵌套残留:成对先剥内层,外层开口标签由独立标签规则兜底(TS 顺序执行同款)
    assert_eq!(qq_comments::strip_qq_comment_tags("[em]a[em]b[/em]c[/em]d"), "acd");
    // 空白折叠(仅 ≥2 个连续空白)与 trim
    assert_eq!(qq_comments::strip_qq_comment_tags("多  个   空白"), "多 个 空白");
    assert_eq!(qq_comments::strip_qq_comment_tags("  尾随 \t "), "尾随");
    // 未闭合的 [em]:第 1 条不成对不剥,但第 4 条独立标签规则(em=2 字母)与 TS
    // 同样会剥掉;单字母/超长字母标签保留(TS \[\/?[a-z]{2,8}\] 边界一致)
    assert_eq!(qq_comments::strip_qq_comment_tags("文本[em]没有闭合"), "文本没有闭合");
    assert_eq!(
        qq_comments::strip_qq_comment_tags("保留[abcdefghi]九个字母"),
        "保留[abcdefghi]九个字母"
    );
    // HTML 实体:TS 顺序为先 decodeEntities 再 strip(解码在 qq_comments 内完成),
    // strip 本身不碰实体
    assert_eq!(
        qq_comments::strip_qq_comment_tags(&qq_comments::decode_entities("a&amp;b&nbsp;c")),
        "a&b c"
    );
    assert_eq!(qq_comments::strip_qq_comment_tags("a&amp;b&nbsp;c"), "a&amp;b&nbsp;c");
}

/// TS normalizeKugouCover(kugou.ts 37-46):{size} 占位、三位数字段升档、原样返回。
#[test]
fn duipai_kugou_cover_normalize() {
    let v = |s: &str| Value::String(s.to_string());
    // {size} 占位(全局替换)
    assert_eq!(
        kugou_search::normalize_kugou_cover(
            &v("http://imge.kugou.com/stdmusic/{size}/20250125/x.jpg"),
            480
        ),
        Some("http://imge.kugou.com/stdmusic/480/20250125/x.jpg".to_string())
    );
    // 三位数字段 → 目标档(仅首个)
    assert_eq!(
        kugou_search::normalize_kugou_cover(&v("http://imge.kugou.com/stdmusic/120/abc.jpg"), 480),
        Some("http://imge.kugou.com/stdmusic/480/abc.jpg".to_string())
    );
    // 四位数字段不匹配(\d{3} 后需紧跟 '/';与 TS 一致)
    assert_eq!(
        kugou_search::normalize_kugou_cover(&v("http://imge.kugou.com/stdmusic/1200/abc.jpg"), 480),
        Some("http://imge.kugou.com/stdmusic/1200/abc.jpg".to_string())
    );
    // 非酷狗域名不改写
    assert_eq!(
        kugou_search::normalize_kugou_cover(&v("http://example.com/120/x.jpg"), 480),
        Some("http://example.com/120/x.jpg".to_string())
    );
    // 空 → None(TS null)
    assert_eq!(kugou_search::normalize_kugou_cover(&v(""), 480), None);
    assert_eq!(kugou_search::normalize_kugou_cover(&Value::Null, 480), None);
    // 数字/字符串之外的原样
    assert_eq!(
        kugou_search::normalize_kugou_cover(&v("http://singerimg.kugou.com/uploadpic/softhead/120/y.jpg"), 150),
        Some("http://singerimg.kugou.com/uploadpic/softhead/150/y.jpg".to_string())
    );
}

/// TS songFromKugouFileItem(kugou.ts 106-136):filename 按 " - " 拆分,
/// hash 取 hash || 320hash || sqhash 首个非空。
#[test]
fn duipai_kugou_file_item_split() {
    let it = serde_json::json!({
        "hash": "aaaa",
        "320hash": "bbbb",
        "filename": "周杰伦 - 晴天",
        "album_name": "叶惠美",
        "album_id": "966846",
        "album_audio_id": 32100650,
        "duration": 269,
        "privilege": 10,
        "pay_type": 3,
        "trans_param": { "union_cover": "http://imge.kugou.com/stdmusic/{size}/c.jpg" }
    });
    let song = kugou_search::song_from_kugou_file_item(&it, "").expect("song");
    assert_eq!(song["id"], "kg-AAAA");
    assert_eq!(song["title"], "晴天");
    assert_eq!(song["artist"], "周杰伦");
    assert_eq!(song["album"], "叶惠美");
    assert_eq!(song["kugouHash"], "AAAA");
    assert_eq!(song["kugouMixId"], "32100650");
    assert_eq!(song["kugouAlbumId"], "966846");
    assert_eq!(song["duration"], 269);
    assert_eq!(song["vipOnly"], true);
    assert_eq!(
        song["coverUrl"],
        "http://imge.kugou.com/stdmusic/480/c.jpg"
    );
    // hash 缺失时回退 320hash
    let it2 = serde_json::json!({ "hash": "", "320hash": "BBBB", "filename": "单曲" });
    let song2 = kugou_search::song_from_kugou_file_item(&it2, "").expect("song2");
    assert_eq!(song2["kugouHash"], "BBBB");
    // 无 " - " 分隔:整体作歌名,歌手用 fallback(空 fallback → 未知)
    let it3 = serde_json::json!({ "hash": "CCCC", "filename": "纯音乐" });
    let song3 = kugou_search::song_from_kugou_file_item(&it3, "").expect("song3");
    assert_eq!(song3["title"], "纯音乐");
    assert_eq!(song3["artist"], "未知");
    // 多段 " - ":首段们全部作歌手(TS slice(0,-1).join(' - '))
    let it4 = serde_json::json!({ "hash": "DDDD", "filename": "A - B - C" });
    let song4 = kugou_search::song_from_kugou_file_item(&it4, "").expect("song4");
    assert_eq!(song4["artist"], "A - B");
    assert_eq!(song4["title"], "C");
    // 无 filename → None
    assert!(kugou_search::song_from_kugou_file_item(&serde_json::json!({"hash": "E"}), "").is_none());
}

/// TS climax_info 条件(kugou.ts 292-299):end > start+3000 且 start > 0,
/// 数值为毫秒字符串(实测)。取不到/不满足 → 空数组(TS null)。
#[test]
fn duipai_kugou_climax_points() {
    // 晴天实测值:start 84170 / end 142170(字符串数字)
    let info = serde_json::json!({
        "songName": "晴天",
        "climax_info": { "timelength": "58000", "start_time": "84170", "end_time": "142170" }
    });
    let points = kugou_search::climax_points_from_info(&info);
    assert_eq!(points.len(), 1);
    assert_eq!(points[0]["timeMs"], 84170);
    assert_eq!(points[0]["kind"], "climax");

    // 片段太短(<3s)不标
    let short = serde_json::json!({ "climax_info": { "start_time": 100000, "end_time": 102000 } });
    assert!(kugou_search::climax_points_from_info(&short).is_empty());
    // start 为 0 不标
    let zero = serde_json::json!({ "climax_info": { "start_time": 0, "end_time": 50000 } });
    assert!(kugou_search::climax_points_from_info(&zero).is_empty());
    // 无 climax_info → 空
    assert!(kugou_search::climax_points_from_info(&serde_json::json!({"songName": "x"})).is_empty());
    // 数字型字段同样兼容
    let numeric = serde_json::json!({ "climax_info": { "start_time": 84170, "end_time": 142170 } });
    assert_eq!(kugou_search::climax_points_from_info(&numeric)[0]["timeMs"], 84170);
}

/// TS kg_song_from_search_item(kugou.ts 70-97):hash 档位选择与 vipOnly/favCount 判定。
#[test]
fn duipai_kugou_search_item_shape() {
    let it = serde_json::json!({
        "SQFileHash": "SQ1", "HQFileHash": "HQ1", "FileHash": "F1",
        "SongName": "发如雪", "SingerName": "周杰伦", "AlbumName": "十一月的萧邦",
        "Duration": 299, "OwnerCount": 2508062, "PayType": 3, "Privilege": 10,
        "MixSongID": "32029513", "EMixSongID": null, "AlbumID": "958909",
        "Image": "http://imge.kugou.com/stdmusic/{size}/x.jpg"
    });
    let song = kugou_search::kg_song_from_search_item(&it).expect("song");
    // SQ 优先
    assert_eq!(song["kugouHash"], "SQ1");
    assert_eq!(song["id"], "kg-SQ1");
    assert_eq!(song["source"], "KUGOU");
    assert_eq!(song["vipOnly"], true);
    assert_eq!(song["favCount"], 2508062);
    assert_eq!(song["coverUrl"], "http://imge.kugou.com/stdmusic/480/x.jpg");
    // 无 SQ → HQ
    let it2 = serde_json::json!({ "HQFileHash": "hq2", "FileHash": "f2", "SongName": "x" });
    let song2 = kugou_search::kg_song_from_search_item(&it2).expect("song2");
    assert_eq!(song2["kugouHash"], "HQ2");
    // 免费曲(PayType 0):vipOnly false;favCount 0 不带字段
    let it3 = serde_json::json!({ "FileHash": "f3", "SongName": "x", "PayType": 0, "Privilege": 0, "OwnerCount": 0 });
    let song3 = kugou_search::kg_song_from_search_item(&it3).expect("song3");
    assert_eq!(song3["vipOnly"], false);
    assert!(song3.get("favCount").is_none());
    // 无歌名 → None
    assert!(kugou_search::kg_song_from_search_item(&serde_json::json!({"FileHash": "f"})).is_none());
}

// ============================ 真机联调 ============================

/// api:qqSearch → qq_search("周杰伦"):非空结果,每条带 qqMid(songmid)字段,
/// id/来源/时长 形状与 TS Song 一致。QQ 匿名搜索偶发 code 2001 空结果,重试兜底。
#[tokio::test]
async fn live_qq_search_songs_with_songmid() {
    let _gate = QQ_GATE.lock().await;
    let mut last_err: Option<String> = None;
    for attempt in 0..7u32 {
        match qq_search::qq_search("周杰伦", 1).await {
            Ok(v) if !arr(&v).is_empty() => {
                let list = arr(&v);
                // 首条核心字段
                let first = &list[0];
                let mid = first["qqMid"].as_str().unwrap_or_default();
                assert!(!mid.is_empty(), "首条结果应有非空 qqMid");
                assert!(first["id"].as_str().unwrap_or_default().starts_with("qq-"));
                assert!(!first["title"].as_str().unwrap_or_default().is_empty());
                assert!(!first["artist"].as_str().unwrap_or_default().is_empty());
                assert_eq!(first["source"], "QQMUSIC");
                assert!(first["duration"].as_i64().unwrap_or(-1) >= 0);
                // 每条都带 songmid(TS qqSongFromItem 过滤掉缺 mid 的条目)
                for it in list {
                    assert!(
                        !it["qqMid"].as_str().unwrap_or_default().is_empty(),
                        "结果条目缺少 qqMid: {}",
                        it["title"]
                    );
                }
                println!(
                    "qq_search 首条:{} - {} (qqMid={mid}, qqId={:?})",
                    first["artist"],
                    first["title"],
                    first.get("qqId").and_then(Value::as_i64)
                );
                return;
            }
            Ok(_) => {
                last_err = Some(format!("第 {attempt} 次为空(code 2001 突发)"));
            }
            Err(e) => {
                last_err = Some(e.to_string());
            }
        }
        sleep_ms(qq_backoff_ms(attempt));
    }
    panic!("qq_search('周杰伦') 重试后仍无结果: {last_err:?}");
}

/// api:comments → qq_comments(晴天 songmid):解析数字 id 后返回非空评论数组,
/// 字段形状 { id, user, avatar, content, time, likes } 与 TS 一致;
/// time 排序与 offset>0 短路一并验证。
#[tokio::test]
async fn live_qq_comments_on_known_songmid() {
    let _gate = QQ_GATE.lock().await;
    // 晴天 songmid 来自 QQ 搜索结果(searchQqSongs("周杰伦") 实测命中,见
    // live_qq_search_songs_with_songmid);此处不重复消耗搜索配额
    let r = qq_comments::qq_comments(QINGTIAN_SONGMID, 0, 20, "hot")
        .await
        .expect("qq_comments http");
    let comments = r["comments"].as_array().expect("comments 应为数组");
    assert!(!comments.is_empty(), "晴天热评池不应为空");
    assert!(r["total"].as_i64().unwrap_or(0) > 0, "total 应为正");
    assert_eq!(r["hasMore"], false);
    let c = &comments[0];
    assert!(!c["id"].as_str().unwrap_or_default().is_empty());
    assert!(!c["user"].as_str().unwrap_or_default().is_empty());
    assert!(c["time"].as_i64().unwrap_or(-1) >= 0, "time 为毫秒");
    assert!(c["likes"].as_i64().unwrap_or(-1) >= 0);
    println!(
        "首条热评:[{}] {} 赞 {} —— {}",
        c["likes"],
        c["user"],
        c["time"],
        c["content"].as_str().unwrap_or_default().chars().take(40).collect::<String>()
    );
    // order=time 本地按时间倒序
    let rt = qq_comments::qq_comments(QINGTIAN_SONGMID, 0, 20, "time")
        .await
        .expect("qq_comments time http");
    let rc = rt["comments"].as_array().expect("time comments 数组");
    for pair in rc.windows(2) {
        assert!(
            pair[0]["time"].as_i64().unwrap_or(0) >= pair[1]["time"].as_i64().unwrap_or(0),
            "time 排序应降序"
        );
    }
    // offset>0:TS 原样短路返回空(无翻页能力)
    let r2 = qq_comments::qq_comments(QINGTIAN_SONGMID, 20, 20, "hot")
        .await
        .expect("offset>0 http");
    assert_eq!(r2["total"], 0);
    assert!(arr(&r2["comments"]).is_empty());
    assert_eq!(r2["hasMore"], false);
}

/// api:qqSearchArtists / api:qqArtistSongs:歌手搜索非空 → 用首个歌手 mid
/// 拉热门歌曲,歌曲形状与 qq_search 一致。
#[tokio::test]
async fn live_qq_artists_and_artist_songs() {
    let _gate = QQ_GATE.lock().await;
    // 歌手段自带 searchSectionWithRetry(3 次空结果重试),测试侧再整体兜一次
    let mut artists: Vec<Value> = Vec::new();
    let mut last_err: Option<String> = None;
    for attempt in 0..5u32 {
        match qq_search::qq_search_artists("周杰伦", 1).await {
            Ok(v) if !arr(&v).is_empty() => {
                artists = arr(&v).to_vec();
                break;
            }
            Ok(_) => last_err = Some(format!("第 {attempt} 次为空(code 2001 突发)")),
            Err(e) => panic!("qq_search_artists http: {e}"),
        }
        sleep_ms(qq_backoff_ms(attempt));
    }
    assert!(!artists.is_empty(), "qq_search_artists('周杰伦') 重试后仍为空: {last_err:?}");
    let first = &artists[0];
    let mid = first["id"].as_str().unwrap_or_default().to_string();
    assert!(!mid.is_empty(), "歌手条目应有 mid");
    assert!(!first["name"].as_str().unwrap_or_default().is_empty());
    println!("首个歌手:{} (mid={mid})", first["name"]);

    for attempt in 0..4u32 {
        match qq_search::qq_artist_songs(&mid, 1).await {
            Ok(v) if !arr(&v).is_empty() => {
                let list = arr(&v);
                let first = &list[0];
                assert!(!first["qqMid"].as_str().unwrap_or_default().is_empty());
                assert_eq!(first["source"], "QQMUSIC");
                assert!(!first["title"].as_str().unwrap_or_default().is_empty());
                println!("歌手歌曲首条:{} - {}", first["artist"], first["title"]);
                return;
            }
            Ok(_) => sleep_ms(qq_backoff_ms(attempt)),
            Err(e) => panic!("qq_artist_songs http: {e}"),
        }
    }
    panic!("qq_artist_songs 重试后仍无结果(code 2001 突发)");
}

/// api:kugouSearch → kugou_search("周杰伦"):非空结果,hash/来源/vipOnly 形状正确。
#[tokio::test]
async fn live_kugou_search_songs() {
    let v = kugou_search::kugou_search("周杰伦", 1, 30)
        .await
        .expect("kugou_search http");
    let list = arr(&v);
    assert!(!list.is_empty(), "kugou_search('周杰伦') 不应为空");
    for it in list {
        let hash = it["kugouHash"].as_str().unwrap_or_default();
        assert!(!hash.is_empty(), "条目缺少 kugouHash");
        assert_eq!(hash, hash.to_uppercase(), "hash 应为大写");
        assert_eq!(it["id"].as_str().unwrap_or_default(), format!("kg-{hash}"));
        assert!(!it["title"].as_str().unwrap_or_default().is_empty());
        assert_eq!(it["source"], "KUGOU");
        assert!(it["duration"].as_i64().unwrap_or(-1) >= 0);
    }
    println!(
        "kugou_search 首条:{} - {} (hash={})",
        list[0]["artist"],
        list[0]["title"],
        list[0]["kugouHash"]
    );
}

/// api:songClimax → kugou_search 结果 hash → getSongInfo climax_info → 高潮点。
/// 优先晴天(实测 start 84170ms),否则在搜索结果前 5 条里找首个有高潮段的。
#[tokio::test]
async fn live_kugou_climax_from_search_hash() {
    let v = kugou_search::kugou_search("周杰伦", 1, 30)
        .await
        .expect("kugou_search http");
    let list = arr(&v);
    assert!(!list.is_empty());
    let mut candidates: Vec<String> = Vec::new();
    if let Some(qing) = list
        .iter()
        .find(|it| it["title"].as_str().map(|t| t.contains("晴天")).unwrap_or(false))
    {
        candidates.push(qing["kugouHash"].as_str().unwrap_or_default().to_string());
    }
    for it in list.iter().take(5) {
        let h = it["kugouHash"].as_str().unwrap_or_default().to_string();
        if !candidates.contains(&h) {
            candidates.push(h);
        }
    }
    let mut found: Option<(String, Vec<Value>)> = None;
    for hash in &candidates {
        if hash.is_empty() {
            continue;
        }
        // 走原始 info + 纯函数提取(与 kugou_climax 同源)
        let info = kugou_search::kugou_song_info(hash)
            .await
            .unwrap_or_else(|e| panic!("kugou_song_info({hash}) http: {e}"));
        let points = kugou_search::climax_points_from_info(&info);
        if !points.is_empty() {
            found = Some((hash.clone(), points));
            break;
        }
    }
    let (hash, points) = found.expect("前几条搜索结果里应有至少一条带 climax_info");
    let p = &points[0];
    assert!(p["timeMs"].as_i64().unwrap_or(0) > 0, "高潮点毫秒应 > 0");
    assert_eq!(p["kind"], "climax");
    println!("高潮点 hash={hash} timeMs={}", p["timeMs"]);
    // 便捷封装 kugou_climax 与上同源
    let pts = kugou_search::kugou_climax(&hash)
        .await
        .expect("kugou_climax http");
    assert_eq!(pts[0]["timeMs"], p["timeMs"]);
}

/// api:kugouArtistSongs / 歌手资料:周杰伦(3520)热门歌曲非空 + 资料名称正确。
#[tokio::test]
async fn live_kugou_artist_songs_and_singer_info() {
    let v = kugou_search::kugou_artist_songs(JAY_KUGOU_SINGER_ID, 1)
        .await
        .expect("kugou_artist_songs http");
    let list = arr(&v);
    assert!(!list.is_empty(), "歌手热门歌曲不应为空");
    let first = &list[0];
    assert!(!first["kugouHash"].as_str().unwrap_or_default().is_empty());
    assert!(!first["title"].as_str().unwrap_or_default().is_empty());
    println!(
        "歌手歌曲首条:{} - {} (hash={})",
        first["artist"],
        first["title"],
        first["kugouHash"]
    );
    let profile = kugou_search::kugou_singer_info(JAY_KUGOU_SINGER_ID)
        .await
        .expect("kugou_singer_info http");
    assert_eq!(profile["name"], "周杰伦");
    assert!(profile["musicCount"].as_i64().unwrap_or(0) > 0);
    println!(
        "歌手资料:{} 歌曲 {} 首 avatar={}",
        profile["name"],
        profile["musicCount"],
        profile["avatar"].as_str().unwrap_or_default()
    );
}
