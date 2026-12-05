//! Bilibili WBI 签名对拍(交叉验证)+ 真机联调测试。
//!
//! - 对拍:向 esbuild 打包的 TS 原实现(`.w/wbi.cjs`)喂固定输入,取其输出作断言向量,
//!   Rust 侧必须逐字节一致。打包命令(在仓库根目录):
//!   `npx esbuild src/main/api/wbi.ts --bundle --format=cjs --platform=node --outfile=.w/wbi.cjs`
//!   向量采集:monkey-patch `globalThis.fetch`(固定 nav 密钥)、`Date.now`(固定 wts)、
//!   `crypto.createHash`(捕获 md5 输入 = 规范化 query + mixinKey),`node -e` 一次算出。
//! - 联调:`#[tokio::test]` 直连 B 站(匿名访问)验证 wbi 签名 search 与播放地址解析。
//!
//! 运行:`cargo test --test bili_duipai`(在 src-tauri/ 下)。

// importer.rs(api/mod.rs 的子模块)通过 crate::store 读登录态/写歌单;
// 测试二进制没有 tauri 上下文,用同一文件的最小实现满足符号解析。
#[path = "../src/store.rs"]
mod store;
#[path = "../src/api/mod.rs"]
mod api;

use api::bilibili;
use api::wbi;
use serde_json::Value;

// ============================ 对拍向量(Node 原样输出) ============================

/// 喂给 TS stub 的固定密钥(nav 响应里 wbi_img 文件名去掉扩展名)。
const IMG_KEY: &str = "7cd084941338474fae13ec7637e01ea3";
const SUB_KEY: &str = "49316488148a474a8c3202b33641a5d6";
/// TS getMixinKey(img_key + sub_key) 的输出(Node 实测)。
const MIXIN_KEY: &str = "4a1d2164f33340710a4c9383e1484847";
/// 注入的固定 wts(Date.now → 1730000000000)。
const FIXED_WTS: i64 = 1_730_000_000;

// --- case 1:CJK 关键词 + 空格 ---
// params: { keyword: "周杰伦 演唱会", page: "1", order: "totalrank" }
const CJK_PARAMS: &[(&str, &str)] = &[
    ("keyword", "周杰伦 演唱会"),
    ("page", "1"),
    ("order", "totalrank"),
];
/// md5 输入 = 规范化 query + mixinKey(TS createHash('md5') 实际吃到的字符串)。
const CJK_MD5_INPUT: &str = "keyword=%E5%91%A8%E6%9D%B0%E4%BC%A6%20%E6%BC%94%E5%94%B1%E4%BC%9A&order=totalrank&page=1&wts=17300000004a1d2164f33340710a4c9383e1484847";
const CJK_W_RID: &str = "a40aee865a604934563439f02fb7e05c";

// --- case 2:值/键含特殊字符 !'()*~、空格、+、%、/、?、:、"、emoji ---
// 值先剔除 !'()* 再编码;键不剔除,编码成大写 %XX。
const SPECIALS_PARAMS: &[(&str, &str)] = &[
    ("keyword", "a!b'c(d)e*f~g hi+j%k/l?m:n\"o"),
    ("k!e'y(*)", "v!w(x)y*z~"),
    ("emoji", "🎵🎶 音乐"),
    ("eq", "a=b&c=d"),
];
const SPECIALS_MD5_INPUT: &str = "emoji=%F0%9F%8E%B5%F0%9F%8E%B6%20%E9%9F%B3%E4%B9%90&eq=a%3Db%26c%3Dd&k%21e%27y%28%2A%29=vwxyz~&keyword=abcdef~g%20hi%2Bj%25k%2Fl%3Fm%3An%22o&wts=17300000004a1d2164f33340710a4c9383e1484847";
const SPECIALS_W_RID: &str = "6c81a05e083a0a71a310efc8884c6914";

// --- case 3:空值、+、/、空格、~.-_ ---
const EDGE_PARAMS: &[(&str, &str)] = &[("empty", ""), ("plus", "a+b"), ("slash", "p/q r"), ("tilde", "~.-_")];
const EDGE_MD5_INPUT: &str = "empty=&plus=a%2Bb&slash=p%2Fq%20r&tilde=~.-_&wts=17300000004a1d2164f33340710a4c9383e1484847";
const EDGE_W_RID: &str = "a58529c10264032aab7feca1242c25e5";

// --- buildQuery(纯 encodeURIComponent,!'()* 保持字面量) ---
// input: { a: "x y!z~*'()", b: "周杰伦/音乐?#" }
const BUILD_QUERY_TS: &str = "a=x%20y!z~*'()&b=%E5%91%A8%E6%9D%B0%E4%BC%A6%2F%E9%9F%B3%E4%B9%90%3F%23";

fn to_pairs(params: &[(&str, &str)]) -> Vec<(String, String)> {
    params
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

// ============================ 对拍测试 ============================

#[test]
fn duipai_mixin_key_slicing() {
    assert_eq!(wbi::get_mixin_key(&format!("{IMG_KEY}{SUB_KEY}")), MIXIN_KEY);
}

#[test]
fn duipai_wbi_sign_cjk() {
    let sp = wbi::wbi_sign_pairs(&to_pairs(CJK_PARAMS), MIXIN_KEY, FIXED_WTS);
    // 规范化 query 必须与 TS md5 输入(去掉 32 位 mixinKey 后缀)逐字节一致
    assert_eq!(format!("{}{}", sp.query, MIXIN_KEY), CJK_MD5_INPUT);
    assert_eq!(sp.w_rid, CJK_W_RID);
    assert_eq!(
        sp.pairs,
        vec![
            ("keyword".to_string(), "周杰伦 演唱会".to_string()),
            ("page".to_string(), "1".to_string()),
            ("order".to_string(), "totalrank".to_string()),
            ("wts".to_string(), FIXED_WTS.to_string()),
            ("w_rid".to_string(), CJK_W_RID.to_string()),
        ]
    );
}

#[test]
fn duipai_wbi_sign_specials() {
    // 键含 !'(*):urlEncode 大写 %XX;值剔除 !'()* 后编码;emoji 按 UTF-8 逐字节
    let sp = wbi::wbi_sign_pairs(&to_pairs(SPECIALS_PARAMS), MIXIN_KEY, FIXED_WTS);
    assert_eq!(format!("{}{}", sp.query, MIXIN_KEY), SPECIALS_MD5_INPUT);
    assert_eq!(sp.w_rid, SPECIALS_W_RID);
}

#[test]
fn duipai_wbi_sign_edge() {
    let sp = wbi::wbi_sign_pairs(&to_pairs(EDGE_PARAMS), MIXIN_KEY, FIXED_WTS);
    assert_eq!(format!("{}{}", sp.query, MIXIN_KEY), EDGE_MD5_INPUT);
    assert_eq!(sp.w_rid, EDGE_W_RID);
}

#[test]
fn duipai_build_query() {
    // buildQuery 是纯 encodeURIComponent:!'()* 保持字面量(与 urlEncode 不同)
    let params = to_pairs(&[("a", "x y!z~*'()"), ("b", "周杰伦/音乐?#")]);
    assert_eq!(wbi::build_query(&params), BUILD_QUERY_TS);
}

#[test]
fn duipai_encode_semantics() {
    // encodeURIComponent:不转义 A-Za-z0-9-_.!~*'(),空格 → %20
    assert_eq!(wbi::ts_encode_component("x y!z~*'()a+b"), "x%20y!z~*'()a%2Bb");
    // urlEncode:wbi 侧在 encodeURIComponent 基础上把 !'()* 转成大写 %XX
    assert_eq!(wbi::url_encode("x y!z~*'()a+b"), "x%20y%21z~%2A%27%28%29a%2Bb");
    // 签名值先剔除 !'()*
    assert_eq!(wbi::url_encode(&"v!w(x)y*z~".replace(['!', '\'', '(', ')', '*'], "")), "vwxyz~");
}

// ============================ pick_best_dash_audio 单元测试 ============================

#[test]
fn unit_pick_best_priority_and_bandwidth() {
    // 乱序数组:取优不靠"碰巧第一条就对";空 base_url 过滤;同档位带宽降序
    let audios = serde_json::json!([
        { "id": 30216, "baseUrl": "https://u64", "bandwidth": 50000, "size": 1 },
        { "id": 30280, "baseUrl": "https://mid320", "bandwidth": 200000, "size": 2 },
        { "id": 30232, "baseUrl": "", "bandwidth": 900000, "size": 3 },
        { "id": 30280, "baseUrl": "https://hi320", "bandwidth": 280000, "size": 4 }
    ]);
    let best = bilibili::pick_best_dash_audio(audios.as_array().unwrap()).unwrap();
    assert_eq!(best, bilibili::DashAudio {
        id: 30280,
        base_url: "https://hi320".to_string(),
        bandwidth: 280000,
        size: 4,
    });
}

#[test]
fn unit_pick_best_snake_case_and_fallback() {
    // base_url 蛇形键兼容;无 30280 时取 30232(即便 30216 排在首位且带宽更大)
    let audios = serde_json::json!([
        { "id": 30216, "base_url": "https://u64", "bandwidth": 800000, "size": 1 },
        { "id": 30232, "base_url": "https://u132", "bandwidth": 100000, "size": 2 }
    ]);
    let best = bilibili::pick_best_dash_audio(audios.as_array().unwrap()).unwrap();
    assert_eq!(best.id, 30232);
    assert_eq!(best.base_url, "https://u132");
    assert_eq!(bilibili::dash_audio_quality(30232), "132k");
}

#[test]
fn unit_pick_best_none() {
    assert!(bilibili::pick_best_dash_audio(&[]).is_none());
    let empty_base = serde_json::json!([{ "id": 30280, "baseUrl": "" }]);
    assert!(bilibili::pick_best_dash_audio(empty_base.as_array().unwrap()).is_none());
}

// ============================ 真机联调(直连 B 站,匿名) ============================

#[tokio::test]
async fn live_wbi_signed_search() {
    let json = bilibili::search("周杰伦", 1, "totalrank")
        .await
        .expect("wbi signed search should succeed");
    assert_eq!(
        json.get("code").and_then(Value::as_i64),
        Some(0),
        "search code != 0: {}",
        json
    );
    let result = json
        .pointer("/data/result")
        .and_then(Value::as_array)
        .expect("data.result array");
    assert!(!result.is_empty(), "data.result should not be empty");
    assert!(
        result
            .iter()
            .any(|it| it.get("bvid").and_then(Value::as_str).is_some_and(|s| !s.is_empty())),
        "no bvid in search results"
    );
}

#[tokio::test]
async fn live_resolve_play_url_dash_audio() {
    // 先搜索拿 bvid,再从分P列表拿 cid(TS getCidForPage 路径),最后解析播放地址。
    // 匿名可看低码率(30216 64k),可接受。
    let json = bilibili::search("周杰伦", 1, "totalrank")
        .await
        .expect("search should succeed");
    assert_eq!(json.get("code").and_then(Value::as_i64), Some(0));
    let bvids: Vec<String> = json
        .pointer("/data/result")
        .and_then(Value::as_array)
        .expect("data.result array")
        .iter()
        .filter_map(|it| {
            it.get("bvid")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        })
        .take(3)
        .collect();
    assert!(!bvids.is_empty(), "no bvid in search results");

    let mut last_message = String::new();
    for bvid in &bvids {
        let cid = bilibili::get_cid_for_page(bvid, 1)
            .await
            .expect("pagelist should succeed");
        assert!(cid > 0, "cid lookup failed for {bvid}");
        match bilibili::resolve_play_url(bvid, Some(cid), false).await {
            Ok(decision) => {
                if decision.get("has_video").and_then(Value::as_bool) == Some(false) {
                    // dash 纯音频分支
                    let url = decision.get("url").and_then(Value::as_str).expect("url");
                    assert!(url.starts_with("http"), "dash audio url: {url}");
                    let qid = decision
                        .get("quality_id")
                        .and_then(Value::as_i64)
                        .expect("quality_id");
                    assert!(qid > 0, "unexpected quality id {qid}");
                    assert_eq!(
                        decision.get("fragmented").and_then(Value::as_bool),
                        Some(true)
                    );
                    println!(
                        "live dash audio ok: bvid={bvid} cid={cid} quality_id={qid} quality={} url={url}",
                        decision.get("quality").and_then(Value::as_str).unwrap_or("")
                    );
                    return;
                }
                last_message = format!("{bvid} 返回 durl/mp4 兜底而非 dash 音频: {decision}");
            }
            Err(e) => last_message = format!("{bvid}: {e}"),
        }
    }
    panic!("前 3 个搜索结果均未拿到 dash 音频;最后一条信息: {last_message}");
}
