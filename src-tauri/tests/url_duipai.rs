//! QQ / 酷狗取流链路移植的对拍 + 真机联调(url_duipai)。
//!
//! - 纯函数对拍:QQ filename 前缀映射表与响应 filename → 音质标签
//!   (TS qqmusic.ts 346),酷狗 getSongInfo 字段提取(TS kugou.ts 276-316)
//!   与封面归一(TS normalizeKugouCover)。
//! - 真机联调:`#[tokio::test]` 直连 u.y.qq.com / m.kugou.com(匿名,中国直连
//!   网络可达)验证取流返回可播放 http 直链或精确的 no-source 错误码。
//!
//! 运行:`cargo test --test url_duipai`(在 src-tauri/ 下)。

#![allow(dead_code)]

#[path = "../src/api/http.rs"]
mod http;
#[path = "../src/api/qq_url.rs"]
mod qq_url;
#[path = "../src/api/kugou_url.rs"]
mod kugou_url;

use serde_json::Value;

/// 从 URL 提取 host(打印联调结果用)。
fn host_of(url: &str) -> &str {
    let after = url.split("://").nth(1).unwrap_or(url);
    after.split(['/', ':', '?']).next().unwrap_or("")
}

// ============================ 纯函数对拍 ============================

/// TS qqmusic.ts 346:响应 filename 按扩展名反推音质标签。
/// M800*/RS02*(flac)→ FLAC、C400*(m4a)→ M4A、其余(含 M500*.mp3)→ MP3。
#[test]
fn duipai_qq_quality_label_from_filename() {
    assert_eq!(qq_url::qq_quality_label("M8000039MnYb0qxYhV.flac"), "FLAC");
    assert_eq!(qq_url::qq_quality_label("RS020039MnYb0qxYhV.flac"), "FLAC");
    assert_eq!(qq_url::qq_quality_label("C4000039MnYb0qxYhV.m4a"), "M4A");
    assert_eq!(qq_url::qq_quality_label("M5000039MnYb0qxYhV.mp3"), "MP3");
    assert_eq!(qq_url::qq_quality_label("F0000039MnYb0qxYhV.mp3"), "MP3");
    assert_eq!(qq_url::qq_quality_label(""), "MP3");
}

/// QQ filename 前缀映射表:音质档 → (前缀, 扩展名),以及 filename 构造
/// (`前缀 + songmid + .扩展名`,如 M800xxx.flac)。默认 ""/未知档不带 filename
/// (TS 匿名原样请求)。
#[test]
fn duipai_qq_filename_prefix_table() {
    assert_eq!(qq_url::qq_filename_parts(""), None);
    assert_eq!(qq_url::qq_filename_parts("mp3"), Some(("M500", "mp3")));
    assert_eq!(qq_url::qq_filename_parts("128"), Some(("M500", "mp3")));
    assert_eq!(qq_url::qq_filename_parts("320"), Some(("M500", "mp3")));
    assert_eq!(qq_url::qq_filename_parts("m4a"), Some(("C400", "m4a")));
    // 大小写不敏感(trim + 小写归一)
    assert_eq!(qq_url::qq_filename_parts("AAC"), Some(("C400", "m4a")));
    assert_eq!(qq_url::qq_filename_parts("flac"), Some(("M800", "flac")));
    assert_eq!(qq_url::qq_filename_parts("LOSSLESS"), Some(("M800", "flac")));
    assert_eq!(qq_url::qq_filename_parts("hires"), Some(("RS02", "flac")));
    assert_eq!(qq_url::qq_filename_parts("RS02"), Some(("RS02", "flac")));
    assert_eq!(qq_url::qq_filename_parts("unknown"), None);

    assert_eq!(
        qq_url::qq_request_filename("0039MnYb0qxYhV", "flac").as_deref(),
        Some("M8000039MnYb0qxYhV.flac")
    );
    assert_eq!(
        qq_url::qq_request_filename("0039MnYb0qxYhV", "hires").as_deref(),
        Some("RS020039MnYb0qxYhV.flac")
    );
    assert_eq!(qq_url::qq_request_filename("0039MnYb0qxYhV", ""), None);
}

/// 酷狗 getSongInfo.php 字段提取(实测响应形态)+ 音质分档向量(TS 291)
/// + 缺 url(VIP/无版权)→ None。
#[test]
fn duipai_kugou_info_extraction() {
    let json: Value = serde_json::from_str(
        r#"{
        "status": 1, "songName": "小燕子", "fileName": "宝宝巴士 - 小燕子",
        "singerName": "宝宝巴士",
        "albumImg": "http://imge.kugou.com/stdmusic/{size}/20241216/a.jpg",
        "imgUrl": "http://singerimg.kugou.com/uploadpic/softhead/{size}/x.jpg",
        "extName": "mp3", "bitRate": 128, "timeLength": 103,
        "url": "https://sharefs.kugou.com/xxx/v3/2bf254fc.mp3"
    }"#,
    )
    .unwrap();
    let info = kugou_url::kugou_info_from_json(&json).expect("free song must yield info");
    assert_eq!(info["url"], "https://sharefs.kugou.com/xxx/v3/2bf254fc.mp3");
    assert_eq!(info["quality"], "酷狗 128k");
    assert_eq!(
        info["album_img"],
        "http://imge.kugou.com/stdmusic/480/20241216/a.jpg"
    );
    assert_eq!(info["ext"], "mp3");
    assert_eq!(info["name"], "小燕子");
    assert_eq!(info["time_length"], 103);

    // 音质分档向量:ext flac 优先,否则按 bitRate 320/192 分档
    let quality_of = |ext: &str, br: f64| -> String {
        let j = serde_json::json!({ "url": "https://sharefs.kugou.com/a.mp3", "extName": ext, "bitRate": br });
        kugou_url::kugou_info_from_json(&j).unwrap()["quality"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(quality_of("flac", 0.0), "酷狗 FLAC");
    assert_eq!(quality_of("mp3", 320.0), "酷狗 320k");
    assert_eq!(quality_of("mp3", 192.0), "酷狗 192k");
    assert_eq!(quality_of("mp3", 128.0), "酷狗 128k");

    // VIP 专享/无版权实测响应:status 0、无 url → None → 上层归一 kugou-no-source
    let novip: Value = serde_json::json!({
        "status": 0, "extName": "", "bitRate": 0, "timeLength": 0, "fail_process": 12
    });
    assert!(kugou_url::kugou_info_from_json(&novip).is_none());
}

/// TS normalizeKugouCover:{size} 占位替换 + /三位数字/ 尺寸段归一(仅第一处)。
#[test]
fn duipai_kugou_cover_normalize() {
    assert_eq!(
        kugou_url::normalize_kugou_cover("http://imge.kugou.com/stdmusic/{size}/a.jpg"),
        "http://imge.kugou.com/stdmusic/480/a.jpg"
    );
    assert_eq!(
        kugou_url::normalize_kugou_cover("http://singerimg.kugou.com/uploadpic/softhead/{size}/x.jpg"),
        "http://singerimg.kugou.com/uploadpic/softhead/480/x.jpg"
    );
    assert_eq!(
        kugou_url::normalize_kugou_cover("http://imge.kugou.com/stdmusic/150/a.jpg"),
        "http://imge.kugou.com/stdmusic/480/a.jpg"
    );
    // 只替换第一处尺寸段(query 串里的 /240/ 保留)
    assert_eq!(
        kugou_url::normalize_kugou_cover("http://imge.kugou.com/stdmusic/150/a.jpg?x=/240/"),
        "http://imge.kugou.com/stdmusic/480/a.jpg?x=/240/"
    );
    // 非 kugou.com 域名原样返回
    assert_eq!(
        kugou_url::normalize_kugou_cover("http://example.com/a/150/b.jpg"),
        "http://example.com/a/150/b.jpg"
    );
    assert_eq!(kugou_url::normalize_kugou_cover(""), "");
}

// ============================ 真机联调(匿名) ============================

/// QQ 取流:已知免费曲目(匿名 pay.play=0,实测 purl 非空)。
/// 注意:晴天 0039MnYb0qxYhV 是 VIP 专享,匿名 purl 为空(走 qq-no-source),
/// 不要拿它当免费向量。
#[tokio::test]
async fn live_qq_song_url_known_free_songmid() {
    let v = qq_url::get_qq_song_url("002KYRw04NN7vn", "")
        .await
        .expect("get_qq_song_url failed (expected free-song purl)");
    let url = v["url"].as_str().expect("url field missing");
    assert!(url.starts_with("http"), "url must start with http: {url}");
    // 可播放形态:音频扩展名或 qq 流媒体主机
    assert!(
        url.contains(".mp3") || url.contains(".m4a") || url.contains(".flac") || url.contains(".qq.com"),
        "url must contain an audio extension or stream host: {url}"
    );
    let quality = v["quality"].as_str().unwrap_or("");
    assert!(quality.starts_with("QQ音乐 "), "quality must be QQ音乐 *: {quality}");
    println!("live_qq_song_url: quality={quality} host={} url_head={}", host_of(url), url.chars().take(60).collect::<String>());
}

/// QQ 无音源路径:VIP 专享(晴天)匿名 purl 为空 → 精确的 qq-no-source
/// (渲染层跨平台垫底依赖该字符串)。
#[tokio::test]
async fn live_qq_song_url_vip_yields_no_source() {
    let err = qq_url::get_qq_song_url("0039MnYb0qxYhV", "")
        .await
        .expect_err("VIP song should not yield an anonymous purl");
    assert_eq!(err.0, qq_url::QQ_NO_SOURCE, "error code must be exactly qq-no-source");
}

/// 酷狗:搜索(测试助手)→ 取 hash → 取流。每个结果只允许两种形态之一:
/// Ok(http 直链 + 酷狗 * 音质)或 Err(精确 kugou-no-source)——前者免费曲目,
/// 后者 VIP 专享/无版权,均为 TS 语义内的合法结果。
#[tokio::test]
async fn live_kugou_search_then_song_url() {
    let search = kugou_url::kugou_search_basic("周杰伦")
        .await
        .expect("kugou_search_basic failed");
    let lists = search["lists"].as_array().expect("lists field missing");
    assert!(!lists.is_empty(), "search returned no songs");
    assert!(search["total"].as_i64().unwrap_or(0) > 0, "total must be positive");

    // 前 5 条逐一取流:断言形态,并统计两分支(命中一条 url 即记录)
    let mut ok_host = String::new();
    let mut no_source = 0usize;
    for item in lists.iter().take(5) {
        // TS 73:SQFileHash || HQFileHash || FileHash(同序大写)
        let hash = ["sq_hash", "hq_hash", "hash"]
            .iter()
            .map(|k| item[*k].as_str().unwrap_or(""))
            .find(|h| !h.is_empty())
            .expect("item has no hash");
        assert_eq!(hash.len(), 32, "kugou hash must be 32-char: {hash}");
        assert!(hash.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
        match kugou_url::get_kugou_song_url(hash).await {
            Ok(v) => {
                let url = v["url"].as_str().expect("url field missing");
                assert!(url.starts_with("http"), "url must start with http: {url}");
                let q = v["quality"].as_str().unwrap_or("");
                assert!(q.starts_with("酷狗 "), "quality must be 酷狗 *: {q}");
                if ok_host.is_empty() {
                    ok_host = host_of(url).to_string();
                    println!("live_kugou: url host={ok_host} quality={q} (hash={hash})");
                }
            }
            Err(e) => {
                assert_eq!(e.0, kugou_url::KUGOU_NO_SOURCE, "error code must be exactly kugou-no-source");
                no_source += 1;
            }
        }
    }
    println!("live_kugou: 5 hashes → {no_source} kugou-no-source, {} with url (host={ok_host})", 5 - no_source);
}

/// 酷狗取流 Ok 分支:已知免费曲目(宝宝巴士《小燕子》,实测返回 sharefs 直链;
/// 周杰伦热门曲目全是 VIP,搜索链路只踩得到 no-source 分支)。
#[tokio::test]
async fn live_kugou_song_url_known_free_hash() {
    let v = kugou_url::get_kugou_song_url("2BF254FC2EA9A05658F8E25286885FCC")
        .await
        .expect("get_kugou_song_url failed (expected free-song url)");
    let url = v["url"].as_str().expect("url field missing");
    assert!(url.starts_with("http"), "url must start with http: {url}");
    let q = v["quality"].as_str().unwrap_or("");
    assert!(q.starts_with("酷狗 "), "quality must be 酷狗 *: {q}");
    println!("live_kugou_free: quality={q} host={} url_head={}", host_of(url), url.chars().take(60).collect::<String>());
}
