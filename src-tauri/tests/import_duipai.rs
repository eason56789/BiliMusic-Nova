//! 歌单导入通道移植的对拍 + 真机联调(import_duipai)。
//!
//! 全部被测代码已挂在库 crate 上(`bilimusic_lib::api::{link_import, sync_delta,
//! importer, netease, wbi}`),这里只做断言,不再用 `#[path]` 复制模块
//! (importer 依赖 `crate::store`,复制会与库内 store 语义分叉)。
//!
//! - 对拍:向 esbuild 打包的 TS 原实现喂固定输入,取其输出作断言向量。
//!   1. `parsePlaylistLink`(`src/main/api/linkImport.ts` 46-108):23 条 URL,
//!      覆盖网易云(含 hash 路由/短链)、QQ(含 taoge.html/App 短链)、酷狗
//!      (special 路径/概念版 global_specialid/plist/t1 短链)与各类拒绝用例;
//!   2. `computeSyncPlan`(`src/main/syncDelta.ts`):12 组输入,覆盖远端删除、
//!      手动新增、顺序重排、不完整拉取、重复 id 等语义;
//!   3. 酷狗签名 `kgAndroidSign` / `kgLiteSign` / `kgWebSign`
//!      (`src/main/api/qqkugou.ts`):固定参数集逐字节断言 md5;
//!   4. 酷狗设备 mid(TS `getOrCreateKugouMid` 的 md5→十进制大整数转换)。
//!
//!   向量采集(仓库根目录,TS 原文件 esbuild 打包后 node 实跑):
//!   - `.w/li.ts`(从 linkImport.ts 抽出的 parsePlaylistLink)+ `.w/vec.ts`
//!   - `.w/sd.ts`(syncDelta.ts 副本)+ `.w/sdvec.ts`
//!   - `.w/kgsig.ts`(qqkugou.ts 的四个签名函数副本)+ `.w/kgmid.ts`
//!
//! - 联调(匿名可跑,需网络):
//!   1. `bili_favorite_folders` 未登录 → 空数组(graceful,不 panic);
//!   2. `bili_watch_history` 未登录 → `not_logged_in=true`(code -101);
//!   3. `netease_account` 未登录 → `Ok(None)`(handler 层即 ok([]));
//!   4. `link_import` 对真实公开网易云歌单链接 → platform=netease + id 正确;
//!   5. 网易云公开歌单详情 → 曲目非空(匿名可访问);
//!   6. QQ / 酷狗公开歌单详情 → 曲目非空(匿名可访问);
//!   7. QQ / 酷狗用户歌单未登录 → 精确的「未登录」错误文案。
//!
//! 运行:`cargo test --test import_duipai`(在 src-tauri/ 下)。

#![allow(dead_code)]

use bilimusic_lib::api::{importer, link_import, netease, sync_delta, wbi};
use serde_json::Value;

// ============================ 对拍向量(TS 原样输出) ============================

/// 期望形状:`platform` / `id` / 可选 `globalId` / 可选 `specialId`;
/// `None` = TS 返回 null。
type LinkExpect = (&'static str, &'static str, Option<&'static str>, Option<&'static str>);
type LinkVector = (&'static str, Option<LinkExpect>);

/// `parsePlaylistLink` 的 23 条向量(TS esbuild 实跑输出)。
const LINK_VECTORS: &[LinkVector] = &[
    // ---- 网易云 ----
    (
        "https://music.163.com/playlist?id=3778678",
        Some(("netease", "3778678", None, None)),
    ),
    (
        "https://music.163.com/#/playlist?id=3778678",
        Some(("netease", "3778678", None, None)),
    ),
    (
        "https://music.163.com/playlist/24381616",
        Some(("netease", "24381616", None, None)),
    ),
    // song?id= 必须拒绝(避免误判成歌单)
    ("https://music.163.com/song?id=123456", None),
    // 网易云短链 → platform + 空 id(调用方跟随)
    ("https://163cn.tv/abcdef", Some(("netease", "", None, None))),
    ("163cn.tv/xyz", Some(("netease", "", None, None))),
    // ---- QQ ----
    (
        "https://y.qq.com/n/ryqq/playlist/7481325177",
        Some(("qq", "7481325177", None, None)),
    ),
    (
        "https://y.qq.com/n/yqq/playlist/7481325177.html",
        Some(("qq", "7481325177", None, None)),
    ),
    (
        "https://y.qq.com/n2/m/share/details/taoge.html?id=7481325177",
        Some(("qq", "7481325177", None, None)),
    ),
    (
        "https://y.qq.com/n2/m/share/details/taoge.html?ADTAG=myqq&from=myqq&channel=10007100&id=7481325177&type=cd",
        Some(("qq", "7481325177", None, None)),
    ),
    (
        "https://i.y.qq.com/n2/m/share/details/taoge.html?platform=11&appshare=android_qq&appversion=10030008&hosteuin=7e4i7evz7enq&id=7481325177&type=cd",
        Some(("qq", "7481325177", None, None)),
    ),
    // QQ App 短链 → 空 id 待跟随
    (
        "https://c6.y.qq.com/base/fcgi-bin/u?__=AbCdEf",
        Some(("qq", "", None, None)),
    ),
    // 专辑页不是歌单
    ("https://y.qq.com/n/ryqq/albumDetail/0012345678", None),
    // ---- 酷狗 ----
    (
        "https://www.kugou.com/yy/special/single/9277467.html",
        Some(("kugou", "9277467", None, Some("9277467"))),
    ),
    ("https://www.kugou.com/song/#hash=abc&album_id=123", None),
    (
        "https://activity.kugou.com/share/detail/index.html?global_specialid=collection_3_80905275_1614_0&specialid=80905275",
        Some((
            "kugou",
            "collection_3_80905275_1614_0",
            Some("collection_3_80905275_1614_0"),
            Some("80905275"),
        )),
    ),
    // plist / t1 短链 → 空 id 待抓页面
    (
        "https://m.kugou.com/plist/list/123456",
        Some(("kugou", "", None, None)),
    ),
    (
        "https://t1.kugou.com/abcdEFGH",
        Some(("kugou", "", None, None)),
    ),
    (
        "https://www.kugou.com/playlist?id=12345",
        Some(("kugou", "12345", None, Some("12345"))),
    ),
    // ---- 拒绝 ----
    ("not a url at all", None),
    ("", None),
    ("https://example.com/playlist?id=1", None),
    // 网易云 album 页无 playlist 语境
    ("https://music.163.com/album?id=32311", None),
];

/// syncDelta 向量:(currentIds, prevSyncedIds, remoteIds, fetchComplete)
/// → (songIds, syncedIds, added, removed)
type SyncVector = (
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
    bool,
    (&'static [&'static str], &'static [&'static str], usize, usize),
);

const SYNC_VECTORS: &[SyncVector] = &[
    // 1. 首次完整同步
    (
        &[],
        &[],
        &["a", "b", "c"],
        true,
        (&["a", "b", "c"], &["a", "b", "c"], 3, 0),
    ),
    // 2. 远端删除 + 手动新增
    (
        &["a", "b", "m1"],
        &["a", "b"],
        &["a", "c"],
        true,
        (&["a", "c", "m1"], &["a", "c"], 1, 1),
    ),
    // 3. 远端顺序重排
    (
        &["a", "b", "c"],
        &["a", "b", "c"],
        &["c", "a", "b"],
        true,
        (&["c", "a", "b"], &["c", "a", "b"], 0, 0),
    ),
    // 4. 不完整拉取:只增不删
    (
        &["a", "b", "m1"],
        &["a", "b"],
        &["a", "b", "z"],
        false,
        (&["a", "b", "m1", "z"], &["a", "b"], 1, 0),
    ),
    // 5. 不完整拉取:无新增
    (
        &["a", "b"],
        &["a", "b"],
        &["a"],
        false,
        (&["a", "b"], &["a", "b"], 0, 0),
    ),
    // 6. 远端清空(完整拉取)
    (&["a", "b"], &["a", "b"], &[], true, (&[], &[], 0, 2)),
    // 7. 全手动歌单
    (
        &["m1", "m2"],
        &[],
        &["a"],
        true,
        (&["a", "m1", "m2"], &["a"], 1, 0),
    ),
    // 8. 重复 id(按数组元素计数)
    (
        &["a", "a", "b"],
        &["a"],
        &["a", "a", "c"],
        true,
        (&["a", "a", "c", "b"], &["a", "a", "c"], 1, 0),
    ),
    // 9. 不完整拉取重复
    (
        &["x"],
        &["x"],
        &["x", "x", "y"],
        false,
        (&["x", "y"], &["x"], 1, 0),
    ),
    // 10. 快照含远端已消失且本地已手动删掉
    (&["b"], &["a", "b"], &["a"], true, (&["a"], &["a"], 1, 1)),
    // 11. 完整:本地顺序不同 + 手动保留末尾
    (
        &["m3", "z", "y"],
        &["z", "y"],
        &["y", "z", "w"],
        true,
        (&["y", "z", "w", "m3"], &["y", "z", "w"], 1, 0),
    ),
    // 12. 空全部完整
    (&[], &[], &[], true, (&[], &[], 0, 0)),
];

// ============================ 对拍测试 ============================

fn expect_link(v: &LinkVector) -> Value {
    match v.1 {
        None => Value::Null,
        Some((platform, id, global_id, special_id)) => {
            let mut obj = serde_json::Map::new();
            obj.insert("platform".into(), Value::String(platform.into()));
            obj.insert("id".into(), Value::String(id.into()));
            if let Some(g) = global_id {
                obj.insert("globalId".into(), Value::String(g.into()));
            }
            if let Some(s) = special_id {
                obj.insert("specialId".into(), Value::String(s.into()));
            }
            Value::Object(obj)
        }
    }
}

/// 逐条对拍 parsePlaylistLink:23 条 URL 与 TS 输出完全一致。
#[test]
fn duipai_parse_playlist_link_all_vectors() {
    let mut failures: Vec<String> = Vec::new();
    for v in LINK_VECTORS {
        let got = match link_import::parse_playlist_link(v.0) {
            Some(p) => p.to_json(),
            None => Value::Null,
        };
        let want = expect_link(v);
        if got != want {
            failures.push(format!(
                "\n  url = {:?}\n  ts  = {}\n  rust= {}",
                v.0,
                serde_json::to_string(&want).unwrap(),
                serde_json::to_string(&got).unwrap()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "parsePlaylistLink 对拍失败({}/{}):\n{}",
        failures.len(),
        LINK_VECTORS.len(),
        failures.join("")
    );
}

/// URI 组件级细节:host 小写、端口剥离、hash 路由、空路径归一为 "/"。
#[test]
fn duipai_url_component_parsing() {
    let u = link_import::Url::parse("HTTPS://Music.163.com:443/#/playlist?id=1").unwrap();
    assert_eq!(u.hostname, "music.163.com");
    assert_eq!(u.pathname, "/");
    assert_eq!(u.hash, "#/playlist?id=1");
    assert_eq!(u.search, "");

    let u = link_import::Url::parse("https://user:pw@music.163.com/playlist?id=7").unwrap();
    assert_eq!(u.hostname, "music.163.com");
    assert_eq!(u.pathname, "/playlist");
    assert_eq!(u.search, "?id=7");

    // 无 scheme 时按 https 补全(TS `https://${raw}`)
    let u = link_import::Url::parse("music.163.com/playlist/1").unwrap();
    assert_eq!(u.hostname, "music.163.com");
    assert_eq!(u.pathname, "/playlist/1");

    // host 含空白 → JS new URL 抛错 → None
    assert!(link_import::Url::parse("not a url at all").is_none());
    assert!(link_import::Url::parse("").is_none());
}

/// 逐组对拍 computeSyncPlan:12 组输入。
#[test]
fn duipai_compute_sync_plan_all_vectors() {
    let to_ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut failures: Vec<String> = Vec::new();
    for (i, (current, prev, remote, complete, want)) in SYNC_VECTORS.iter().enumerate() {
        let plan = sync_delta::compute_sync_plan(
            &to_ids(current),
            &to_ids(prev),
            &to_ids(remote),
            *complete,
        );
        let want_song = to_ids(want.0);
        let want_synced = to_ids(want.1);
        if plan.song_ids != want_song
            || plan.synced_ids != want_synced
            || plan.added != want.2
            || plan.removed != want.3
        {
            failures.push(format!(
                "\n  case#{i}: current={current:?} prev={prev:?} remote={remote:?} complete={complete}\n  ts  = songs {:?} synced {:?} added {} removed {}\n  rust= songs {:?} synced {:?} added {} removed {}",
                want_song, want_synced, want.2, want.3,
                plan.song_ids, plan.synced_ids, plan.added, plan.removed
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "computeSyncPlan 对拍失败({}/{}):\n{}",
        failures.len(),
        SYNC_VECTORS.len(),
        failures.join("")
    );
}

/// 酷狗三套签名与 TS md5 逐字节一致。
#[test]
fn duipai_kugou_signatures() {
    let android: Vec<(String, String)> = vec![
        ("appid".into(), "1005".into()),
        ("clientver".into(), "20489".into()),
        ("clienttime".into(), "1730000000".into()),
        ("mid".into(), "1234567890123456789".into()),
        ("dfid".into(), "-".into()),
        ("uuid".into(), "-".into()),
        ("token".into(), "0".into()),
        ("userid".into(), "0".into()),
        (
            "global_collection_id".into(),
            "collection_3_80905275_1614_0".into(),
        ),
        ("page".into(), "1".into()),
        ("pagesize".into(), "100".into()),
    ];
    // TS kgAndroidSign:platform='normal' 用主盐
    assert_eq!(
        importer::kg_android_sign(&android, "normal"),
        "20eaddfa90ac0651cd05fa20161a16ce"
    );
    // TS kgAndroidSign:platform='concept' 用 lite 盐
    assert_eq!(
        importer::kg_android_sign(&android, "concept"),
        "f97e6190bcfedd84f6298c88d0edae91"
    );

    // TS kgLiteSign(Rs 签名):params 排序 + body 夹在中间
    let lite: Vec<(String, String)> = vec![
        ("dfid".into(), "-".into()),
        ("mid".into(), "1234567890123456789".into()),
        ("uuid".into(), "-".into()),
        ("appid".into(), "3116".into()),
        ("clientver".into(), "11440".into()),
        ("clienttime".into(), "1730000000".into()),
        ("token".into(), "TOKEN123".into()),
        ("userid".into(), "42".into()),
        ("plat".into(), "1".into()),
    ];
    let body = "{\"userid\":\"42\",\"token\":\"TOKEN123\",\"total_ver\":979,\"type\":2,\"page\":1,\"pagesize\":100}";
    assert_eq!(
        importer::kg_lite_sign(&lite, body),
        "48a512d5f62a54462307ed72e41f827b"
    );
    assert_eq!(
        importer::kg_lite_sign(&lite, ""),
        "3027d2713c7c0b42401fd45a0f17a924"
    );

    // TS kgWebSign(Bs 签名):按 "k=v" 字符串排序,无 body
    let web: Vec<(String, String)> = vec![
        ("appid".into(), "1014".into()),
        ("clientver".into(), "9003".into()),
        ("clienttime".into(), "1730000000".into()),
        ("mid".into(), "1234567890123456789".into()),
        ("uuid".into(), "1234567890123456789".into()),
        ("dfid".into(), "-".into()),
        ("userid".into(), "42".into()),
        ("token".into(), "TOKEN123".into()),
        ("type".into(), "2".into()),
        ("page".into(), "1".into()),
        ("pagesize".into(), "100".into()),
        ("plat".into(), "1".into()),
    ];
    assert_eq!(importer::kg_web_sign(&web), "9e7148258ad738267208eb577b4b066c");
    assert_eq!(importer::kg_web_sign(&[]), "794103bf9ab4e62208d6cd94f7dee4fe");
}

/// 酷狗设备 mid:md5 hex → 十进制大整数(TS `BigInt('0x'+hex).toString(10)`)。
#[test]
fn duipai_kugou_mid_decimal_conversion() {
    let hex = wbi::md5_hex("0123456789abcdef0123456789abcdef");
    assert_eq!(
        num_bigint_str(&hex),
        "176905054734845483393488264506404844848"
    );

    let hex = wbi::md5_hex("ffffffffffffffffffffffffffffffff");
    assert_eq!(
        num_bigint_str(&hex),
        "265183101461773944239025811536783939407"
    );
}

/// 等价于 TS `BigInt('0x' + hex).toString(10)`。
fn num_bigint_str(hex: &str) -> String {
    use num_bigint::BigInt;
    BigInt::parse_bytes(hex.as_bytes(), 16)
        .map(|n| n.to_str_radix(10))
        .unwrap()
}

// ============================ 真机联调(匿名) ============================

/// 真实公开网易云歌单(热歌榜,无需登录)。
const NETEASE_PLAYLIST_ID: u64 = 3_778_678;
/// 真实公开 QQ 歌单(实测匿名可访问)。
const QQ_PLAYLIST_ID: &str = "7481325177";
/// 真实公开酷狗歌单 specialid。
const KUGOU_SPECIAL_ID: &str = "9277467";

/// B站收藏夹列表:未登录时必须优雅返回 [](TS catch → [])。
/// 匿名请求接口返回 code=-400「请求错误」/ -101「账号未登录」,都不应 panic/Err。
#[tokio::test]
async fn live_bili_fav_folders_not_logged_in_is_empty() {
    let folders = importer::bili_favorite_folders().await;
    println!(
        "[live] bili_favorite_folders(未登录) → {} 项(期望 0,优雅降级)",
        folders.len()
    );
    assert!(
        folders.is_empty(),
        "未登录时收藏夹列表应为空数组,实际 {} 项",
        folders.len()
    );
}

/// B站播放记录:未登录必须给出 not_logged_in=true(code -101)。
#[tokio::test]
async fn live_bili_watch_history_not_logged_in() {
    let r = importer::bili_watch_history(1).await;
    println!(
        "[live] bili_watch_history(未登录) → songs={} complete={} notLoggedIn={}",
        r.songs.len(),
        r.complete,
        r.not_logged_in
    );
    assert!(r.not_logged_in, "未登录必须返回 notLoggedIn=true");
    assert!(!r.complete, "未登录时 complete 必须为 false(同步只增不删)");
    assert!(r.songs.is_empty());
}

/// 网易云用户歌单:未登录时 netease_account 返回 Ok(None),handler 层即 ok([])。
#[tokio::test]
async fn live_netease_user_playlists_not_logged_in() {
    let acct = importer::netease_account().await;
    println!(
        "[live] netease_account(匿名) → is_some={:?}",
        acct.as_ref().map(|a| a.is_some())
    );
    match acct {
        Ok(None) => {}
        Ok(Some(a)) => println!("[live] 本机已登录网易云(account={a}),跳过未登录断言"),
        Err(e) => panic!("匿名调用 netease_account 不应报错(TS 无此路径):{e}"),
    }
}

/// 链接解析 + 真实公开网易云歌单:平台/id 正确,且能拉到非空曲目。
#[tokio::test]
async fn live_link_import_public_netease_playlist() {
    let url = format!("https://music.163.com/playlist?id={NETEASE_PLAYLIST_ID}");
    let parsed = link_import::parse_playlist_link(&url).expect("公开歌单链接必须可解析");
    assert_eq!(parsed.platform, "netease");
    assert_eq!(parsed.id, NETEASE_PLAYLIST_ID.to_string());
    println!(
        "[live] parsePlaylistLink(公开网易云) → platform={} id={}",
        parsed.platform, parsed.id
    );

    // 完整拉取(playlist_songs + song_from_netease),匿名可访问
    let detail = netease::playlist_songs(NETEASE_PLAYLIST_ID)
        .await
        .expect("公开网易云歌单详情应可匿名访问");
    let songs = detail
        .get("songs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let name = detail.get("name").and_then(Value::as_str).unwrap_or("");
    println!(
        "[live] netease playlist {} → name={:?} songs={}",
        NETEASE_PLAYLIST_ID,
        name,
        songs.len()
    );
    if songs.is_empty() {
        // 网易云 -462 风控(外部因素)会让匿名请求拿不到曲目;此时跳过而不是判失败
        let risk = netease::is_risk_control_active().await;
        assert!(risk, "公开网易云歌单曲目不应为空(且非风控)");
        eprintln!("[skip] 网易云风控生效,跳过曲目断言");
        return;
    }

    // 归一化后的 Song 形状:netease- 前缀 id + NETEASE 来源
    let mapped = netease::song_from_netease(&songs[0]);
    let id = mapped.get("id").and_then(Value::as_str).unwrap_or("");
    assert!(
        id.starts_with("netease-"),
        "归一化 id 应以 netease- 开头,实际 {id:?}"
    );
    assert_eq!(mapped.get("source").and_then(Value::as_str), Some("NETEASE"));
}

/// QQ 公开歌单详情:匿名可拉到非空曲目(隐私/失效等平台侧变化只打印)。
#[tokio::test]
async fn live_qq_public_playlist() {
    match importer::fetch_qq_playlist(QQ_PLAYLIST_ID).await {
        Ok(pl) => {
            println!(
                "[live] qq playlist {} → name={:?} songs={} cover={:?}",
                QQ_PLAYLIST_ID,
                pl.name,
                pl.songs.len(),
                pl.cover_url
            );
            assert!(!pl.songs.is_empty(), "公开 QQ 歌单曲目不应为空");
            let first = &pl.songs[0];
            assert_eq!(first.get("source").and_then(Value::as_str), Some("QQMUSIC"));
            assert!(
                first
                    .get("id")
                    .and_then(Value::as_str)
                    .map(|s| s.starts_with("qq-"))
                    .unwrap_or(false),
                "QQ 歌曲 id 应以 qq- 开头"
            );
        }
        Err(e) => {
            // 歌单可能已被设为隐私/删除(平台侧变化),打印但不视为移植缺陷
            println!("[live] qq playlist {} 不可匿名访问:{e}", QQ_PLAYLIST_ID);
        }
    }
}

/// QQ / 酷狗用户歌单:未登录时必须报「未登录」而非网络错误。
#[tokio::test]
async fn live_qq_kugou_user_playlists_not_logged_in() {
    let qq = importer::qq_user_playlists().await;
    println!("[live] qq_user_playlists(未登录) → {:?}", qq.as_ref().err());
    assert_eq!(qq.err().as_deref(), Some("未登录 QQ 音乐"));

    for platform in ["normal", "concept"] {
        let kg = importer::kugou_user_playlists(platform).await;
        println!(
            "[live] kugou_user_playlists({platform},未登录) → {:?}",
            kg.as_ref().err()
        );
        assert_eq!(kg.err().as_deref(), Some("酷狗未登录"));
    }
}

/// 酷狗公开歌单(specialid)详情:匿名可访问。
#[tokio::test]
async fn live_kugou_public_playlist() {
    match importer::fetch_kugou_playlist(KUGOU_SPECIAL_ID).await {
        Ok(pl) => {
            println!(
                "[live] kugou playlist {} → name={:?} songs={}",
                KUGOU_SPECIAL_ID,
                pl.name,
                pl.songs.len()
            );
            assert!(!pl.songs.is_empty(), "酷狗公开歌单曲目不应为空");
            assert_eq!(
                pl.songs[0].get("source").and_then(Value::as_str),
                Some("KUGOU")
            );
        }
        Err(e) => println!("[live] kugou playlist {KUGOU_SPECIAL_ID} 不可匿名访问:{e}"),
    }
}
