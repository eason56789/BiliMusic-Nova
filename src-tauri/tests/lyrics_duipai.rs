//! 歌词管线移植的单元测试 + 交叉验证(对拍)+ 真机联调。
//!
//! - LRC/YRC/pickLines/mergeTranslation/hasRichTiming/QRC parse:
//!   向量采自 esbuild 原样变换的 TS 原实现(脚本 `.w/lyrics_duipai.cjs`,
//!   输出 `.w/lyrics_vectors.json`),Rust 输出必须与其 JSON 逐值一致。
//! - QRC 3DES:向量采自 TS `decryptQrcPayload` 的**解密阶段字节**
//!   (脚本 `.w/qrc_duipai.cjs` hook zlib 在 inflate 前截获),含合成密文
//!   (1/3/4 块 + 13 字节非整块)与真实 QRC 密文前缀(晴天,解密输出以
//!   zlib 头 `78 9c` 开头)。
//! - 联调:直连网易云(匿名)验证 get_netease_lyric(347230) lrc 非空。
//!
//! 运行:`cargo test --test lyrics_duipai`(在 src-tauri/ 下)。
//!
//! 注:三个新模块(api/lyrics.rs / api/qq_lyrics.rs / api/netease_lyric.rs)
//! 尚未挂进 api/mod.rs(集成方接线),此处用 `#[path]` 以同一模块树形态
//! 直接编入测试二进制,`super::` 相对路径与挂载后完全一致。

#![allow(dead_code)]

#[path = "../src/api/http.rs"]
pub mod http;

#[path = "../src/api/netease_crypto.rs"]
pub mod netease_crypto;

#[path = "../src/api/netease.rs"]
pub mod netease;

#[path = "../src/api/lyrics.rs"]
pub mod lyrics;

#[path = "../src/api/qq_lyrics.rs"]
pub mod qq_lyrics;

#[path = "../src/api/netease_lyric.rs"]
pub mod netease_lyric;

use serde_json::{Value, from_str};

/// 网易云 -462 风控(外部因素)探测:命中时跳过依赖它的真机断言。
async fn netease_risk_guard() -> bool { netease::is_risk_control_active().await }

use bilimusic_lib::api::lyrics::{has_rich_timing, merge_translation, parse_lrc, parse_yrc, pick_lines};
use bilimusic_lib::api::qq_lyrics::{
    decrypt_qrc_payload, extract_lyric_content, parse_qrc, qrc_decrypt, qrc_inflate,
};

// ============================ 对拍:JSON 断言辅助 ============================

/// 断言 Rust 产出与 TS 原实现的 JSON 输出逐值一致(Value 相等性忽略键序)。
fn assert_json_eq(actual: &[Value], expected_json: &str, label: &str) {
    let expected: Value = from_str(expected_json)
        .unwrap_or_else(|e| panic!("{label}: embedded expected JSON invalid: {e}"));
    assert_eq!(
        Value::Array(actual.to_vec()),
        expected,
        "{label}: rust output differs from TS duipai vector"
    );
}

// ============================ 对拍:LRC(parseLrc,TS 15-31) ============================

#[test]
fn duipai_parse_lrc() {
    let cases: &[(&str, &str, &str)] = &[
        ("basic", "[00:12.34]hello world", r#"[{"timeMs":12340,"text":"hello world"}]"#),
        (
            "multi-tag",
            "[01:02.5][02:03.25]chorus",
            r#"[{"timeMs":62500,"text":"chorus"},{"timeMs":123250,"text":"chorus"}]"#,
        ),
        (
            "metadata-mixed",
            "[ti:晴天]\n[ar:周杰伦]\n[00:01]正文一\n[00:05]a[b]c",
            r#"[{"timeMs":1000,"text":"正文一"},{"timeMs":5000,"text":"ac"}]"#,
        ),
        ("colon-frac", "[00:10:50]x", r#"[{"timeMs":10500,"text":"x"}]"#),
        (
            "unsorted",
            "[00:30]later\n[00:01.5]earlier",
            r#"[{"timeMs":1500,"text":"earlier"},{"timeMs":30000,"text":"later"}]"#,
        ),
        (
            "empty-text-skipped",
            "[00:01][00:02]\n[00:03]ok",
            r#"[{"timeMs":3000,"text":"ok"}]"#,
        ),
        ("no-tags", "plain line\n[00:04]", "[]"),
        (
            "crlf",
            "[00:01]a\r\n[00:02]b\r\n",
            r#"[{"timeMs":1000,"text":"a"},{"timeMs":2000,"text":"b"}]"#,
        ),
        ("dot-zero", "[00:07.0]zero frac", r#"[{"timeMs":7000,"text":"zero frac"}]"#),
    ];
    for (name, input, expected) in cases {
        assert_json_eq(&parse_lrc(input), expected, &format!("duipai_parse_lrc/{name}"));
    }
}

// ============================ 对拍:YRC(parseYrc,TS 45-94) ============================

#[test]
fn duipai_parse_yrc() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "format-a",
            "[1000,3000](1000,200,0)你(1200,200,0)好(1400,2600,0)世界啊",
            r#"[{"timeMs":1000,"text":"你好世界啊","wordTimes":[1000,1200,1400],"words":[{"timeMs":1000,"text":"你"},{"timeMs":1200,"text":"好"},{"timeMs":1400,"text":"世界啊"}]}]"#,
        ),
        (
            "format-a-empty-word",
            "[1000,3000](1000,100,0)(1200,100,0)好",
            r#"[{"timeMs":1000,"text":"好","wordTimes":[1200],"words":[{"timeMs":1200,"text":"好"}]}]"#,
        ),
        (
            "format-b",
            r#"{"t":0,"c":[{"tx":"编曲: "},{"tx":"Alan Walker"}]}"#,
            r#"[{"timeMs":0,"text":"编曲: Alan Walker"}]"#,
        ),
        (
            "format-b-empty-c",
            r#"{"t":12345,"c":[]}"#,
            "[]",
        ),
        (
            "format-b-bad-json",
            r#"{"t":notjson}"#,
            "[]",
        ),
        (
            "mixed-sorted",
            "{\"t\":0,\"c\":[{\"tx\":\"编曲: \"},{\"tx\":\"Alan Walker\"}]}\n[1000,3000](1000,100,0)(1200,100,0)好\n[2000,500](2000,500,0)排序\ngarbage line",
            r#"[{"timeMs":0,"text":"编曲: Alan Walker"},{"timeMs":1000,"text":"好","wordTimes":[1200],"words":[{"timeMs":1200,"text":"好"}]},{"timeMs":2000,"text":"排序","wordTimes":[2000],"words":[{"timeMs":2000,"text":"排序"}]}]"#,
        ),
    ];
    for (name, input, expected) in cases {
        assert_json_eq(&parse_yrc(input), expected, &format!("duipai_parse_yrc/{name}"));
    }
}

// ============================ 对拍:pickLines(TS 197-203) ============================

#[test]
fn duipai_pick_lines() {
    const YRC_RICH: &str = "[1000,3000](1000,200,0)你(1200,200,0)好(1400,2600,0)世界啊";
    const YRC_SPARSE: &str = "[1000,3000](1000,100,0)(1200,100,0)好";
    const LRC_FIVE: &str = "[00:01]a\n[00:02]b\n[00:03]c\n[00:04]d\n[00:05]e";
    const LRC_TEN: &str = "[00:01]a\n[00:02]b\n[00:03]c\n[00:04]d\n[00:05]e\n[00:06]f\n[00:07]g\n[00:08]h\n[00:09]i\n[00:10]j";

    let cases: Vec<(String, Value, &str)> = vec![
        // yrc 仅 1 行 < lrc 5 行 * 0.6 → 回退 lrc(TS 实测一致)
        (
            "yrc-sparse-lrc-wins".into(),
            serde_json::json!({ "yrc": YRC_RICH, "lrc": LRC_FIVE }),
            r#"[{"timeMs":1000,"text":"a"},{"timeMs":2000,"text":"b"},{"timeMs":3000,"text":"c"},{"timeMs":4000,"text":"d"},{"timeMs":5000,"text":"e"}]"#,
        ),
        (
            "yrc-too-sparse".into(),
            serde_json::json!({ "yrc": YRC_SPARSE, "lrc": LRC_TEN }),
            r#"[{"timeMs":1000,"text":"a"},{"timeMs":2000,"text":"b"},{"timeMs":3000,"text":"c"},{"timeMs":4000,"text":"d"},{"timeMs":5000,"text":"e"},{"timeMs":6000,"text":"f"},{"timeMs":7000,"text":"g"},{"timeMs":8000,"text":"h"},{"timeMs":9000,"text":"i"},{"timeMs":10000,"text":"j"}]"#,
        ),
        (
            "lrc-only".into(),
            serde_json::json!({ "lrc": "[00:01]a\n[00:02]b" }),
            r#"[{"timeMs":1000,"text":"a"},{"timeMs":2000,"text":"b"}]"#,
        ),
        (
            "yrc-only".into(),
            serde_json::json!({ "yrc": YRC_RICH }),
            r#"[{"timeMs":1000,"text":"你好世界啊","wordTimes":[1000,1200,1400],"words":[{"timeMs":1000,"text":"你"},{"timeMs":1200,"text":"好"},{"timeMs":1400,"text":"世界啊"}]}]"#,
        ),
        ("both-empty".into(), serde_json::json!({}), "[]"),
    ];
    for (name, ly, expected) in &cases {
        assert_json_eq(&pick_lines(ly), expected, &format!("duipai_pick_lines/{name}"));
    }
}

// ============================ 对拍:mergeTranslation(TS 133-188) ============================

/// 恒定偏差 -670ms(仿 Faded:yrc 11090 vs lrc/tlyric 10420)的中位数修正路径。
fn merge_fixture_lines() -> Vec<Value> {
    serde_json::from_str(
        r#"[
        {"timeMs":11090,"text":"line one","wordTimes":[11090,11190],"words":[{"text":"w","timeMs":11090}]},
        {"timeMs":15555,"text":"line two","wordTimes":[15555,15655],"words":[{"text":"w","timeMs":15555}]},
        {"timeMs":20123,"text":"line three","wordTimes":[20123,20223],"words":[{"text":"w","timeMs":20123}]},
        {"timeMs":24678,"text":"same","wordTimes":[24678,24778],"words":[{"text":"w","timeMs":24678}]}
    ]"#,
    )
    .unwrap()
}

#[test]
fn duipai_merge_translation_median_offset() {
    let lines = merge_fixture_lines();
    // tlyric 与主歌词恒差 670ms;「same」行译文与原文相同 → 不合并
    let out = merge_translation(&lines, "[00:10.42]译一\n[00:14.885]译二\n[00:19.453]译三\n[00:24.008]same");
    assert_json_eq(
        &out,
        r#"[
        {"timeMs":11090,"text":"line one","wordTimes":[11090,11190],"words":[{"text":"w","timeMs":11090}],"trans":"译一"},
        {"timeMs":15555,"text":"line two","wordTimes":[15555,15655],"words":[{"text":"w","timeMs":15555}],"trans":"译二"},
        {"timeMs":20123,"text":"line three","wordTimes":[20123,20223],"words":[{"text":"w","timeMs":20123}],"trans":"译三"},
        {"timeMs":24678,"text":"same","wordTimes":[24678,24778],"words":[{"text":"w","timeMs":24678}]}
    ]"#,
        "duipai_merge_translation/median-offset",
    );
}

#[test]
fn duipai_merge_translation_no_tlyric() {
    let lines = merge_fixture_lines();
    let out = merge_translation(&lines, "");
    assert_json_eq(
        &out,
        r#"[
        {"timeMs":11090,"text":"line one","wordTimes":[11090,11190],"words":[{"text":"w","timeMs":11090}]},
        {"timeMs":15555,"text":"line two","wordTimes":[15555,15655],"words":[{"text":"w","timeMs":15555}]},
        {"timeMs":20123,"text":"line three","wordTimes":[20123,20223],"words":[{"text":"w","timeMs":20123}]},
        {"timeMs":24678,"text":"same","wordTimes":[24678,24778],"words":[{"text":"w","timeMs":24678}]}
    ]"#,
        "duipai_merge_translation/no-tlyric",
    );
}

// ============================ 对拍:hasRichTiming(TS 210-216) ============================

#[test]
fn duipai_has_rich_timing() {
    let rich = merge_fixture_lines();
    assert!(has_rich_timing(&rich), "rich fixture should be rich");
    let poor = vec![
        serde_json::json!({ "timeMs": 1, "text": "ab" }),
        serde_json::json!({ "timeMs": 2, "text": "cd" }),
    ];
    assert!(!has_rich_timing(&poor), "plain lines should not be rich");
    assert!(!has_rich_timing(&[]), "empty should not be rich");
}

// ============================ 对拍:QRC parse(parseQrc,TS 186-241) ============================

#[test]
fn duipai_parse_qrc_synthetic() {
    // 覆盖:标在字前 / 标在字后 / 三段参 / 无匹配行 / 无逐字标行
    let input = "[8250,3320](0,300,0)雨(300,300,0)下(600,300,0)整(900,2000,0)夜\n\
[12000,2500]副(12100,300)歌(12400,300)前(12700,1000)奏\n\
[15000,2000](15100,400,0)你(15500,400,0)好(15900,1100,0)\n\
[18000,1800]再(18100,400,180)见(18500,1200,0)\n\
this line does not match\n\
[22000,1000](no,tags,here)文字";
    assert_json_eq(
        &parse_qrc(input),
        r#"[
        {"timeMs":8250,"text":"雨下整夜","wordTimes":[0,300,600,900],"words":[{"text":"雨","timeMs":0},{"text":"下","timeMs":300},{"text":"整","timeMs":600},{"text":"夜","timeMs":900}]},
        {"timeMs":12000,"text":"歌前奏","wordTimes":[12100,12400,12700],"words":[{"text":"歌","timeMs":12100},{"text":"前","timeMs":12400},{"text":"奏","timeMs":12700}]},
        {"timeMs":15000,"text":"你好好","wordTimes":[15100,15500,15900],"words":[{"text":"你","timeMs":15100},{"text":"好","timeMs":15500},{"text":"好","timeMs":15900}]},
        {"timeMs":18000,"text":"再见","wordTimes":[18100,18500],"words":[{"text":"再","timeMs":18100},{"text":"见","timeMs":18500}]}
    ]"#,
        "duipai_parse_qrc/synthetic",
    );
}

/// 真实 QRC(晴天)明文头部 XML 片段(12 行)→ TS parseQrc 输出。
/// 片段截断处恰在完整行边界,parseQrc 按行解析不受影响。
#[test]
fn duipai_parse_qrc_real_snippet() {
    let input = concat!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n",
        "<QrcInfos>\n",
        "<QrcHeadInfo SaveTime=\"269\" Version=\"100\"/>\n",
        "<LyricInfo LyricCount=\"1\">\n",
        "<Lyric_1 LyricType=\"1\" LyricContent=\"[ti:晴天]\n",
        "[ar:周杰伦]\n",
        "[al:叶惠美]\n",
        "[by:]\n",
        "[offset:0]\n",
        "[0,2250]晴(0,160)天(160,160) (320,160)-(480,160) (640,160)周(800,160)杰(960,160)伦(1120,160) (1280,160)((1440,160)Jay(1600,160) (1760,160)Chou(1920,160))(2080,160)\n",
        "[2250,2250]词(2250,450)：(2700,450)周(3150,450)杰(3600,450)伦(4050,450)\n",
        "[4500,2250]曲(4500,450)：(4950,450)周(5400,450)杰(5850,450)伦(6300,450)",
    );
    assert_json_eq(
        &parse_qrc(input),
        r#"[{"timeMs":0,"text":"晴天 - 周杰伦 (Jay Chou)","wordTimes":[0,160,320,480,640,800,960,1120,1280,1440,1600,1760,1920,2080],"words":[{"text":"晴","timeMs":0},{"text":"天","timeMs":160},{"text":" ","timeMs":320},{"text":"-","timeMs":480},{"text":" ","timeMs":640},{"text":"周","timeMs":800},{"text":"杰","timeMs":960},{"text":"伦","timeMs":1120},{"text":" ","timeMs":1280},{"text":"(","timeMs":1440},{"text":"Jay","timeMs":1600},{"text":" ","timeMs":1760},{"text":"Chou","timeMs":1920},{"text":")","timeMs":2080}]},{"timeMs":2250,"text":"词：周杰伦","wordTimes":[2250,2700,3150,3600,4050],"words":[{"text":"词","timeMs":2250},{"text":"：","timeMs":2700},{"text":"周","timeMs":3150},{"text":"杰","timeMs":3600},{"text":"伦","timeMs":4050}]},{"timeMs":4500,"text":"曲：周杰伦","wordTimes":[4500,4950,5400,5850,6300],"words":[{"text":"曲","timeMs":4500},{"text":"：","timeMs":4950},{"text":"周","timeMs":5400},{"text":"杰","timeMs":5850},{"text":"伦","timeMs":6300}]}]"#,
        "duipai_parse_qrc/real-snippet",
    );
}

// ============================ 对拍:QRC 3DES(自定义位序,逐字节) ============================
// 向量 = TS decryptQrcPayload 解密阶段字节(.w/qrc_duipai.cjs hook zlib 截获),
// key = '!@#)(*$%123ZXC!@!@#)(NHL',D-E-D 轮序。

#[test]
fn duipai_3des_synthetic() {
    let vectors: &[(&str, &str)] = &[
        // 单块
        ("0011223344556677", "3f706d43d53196a8"),
        // 3 块
        (
            "000102030405060708090a0b0c0d0e0f1011121314151617",
            "60be2354cdfdf5f2cf8721e8cce8fb7d0607fc415d026c55",
        ),
        // 13 字节:非整块 → 零填充解密后截回原长度(TS 156-162)
        ("a1b2c3d4e5f60718293a4b5c6d", "b3d75b5478844706245b4fce4e"),
        // 4 块
        (
            "5152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f70",
            "f06b3ae3d02b3295f0f0821d7256963f1b9dc45b771ec88f021cc51a332657b4",
        ),
    ];
    for (i, (input, expected)) in vectors.iter().enumerate() {
        let out = qrc_decrypt(input).unwrap_or_else(|e| panic!("vector {i}: decrypt failed: {e}"));
        assert_eq!(
            hex::encode(&out),
            *expected,
            "duipai_3des_synthetic vector {i}: decrypt bytes differ from TS"
        );
    }
}

/// 真实 QRC 密文(晴天 0039MnYb0qxYhV,musicu.fcg GetPlayLyricInfo)前 64 个
/// hex 字符(4 块)的解密对拍;解密输出以 zlib 头 `78 9c` 开头,印证 TS
/// 「解密后带 zlib 头 → inflateSync」链路(TS 164 注释)。
#[test]
fn duipai_3des_real_qrc_prefix() {
    const HEX_IN: &str = "E5D94A70C91F702238E3DD4AEC7EC2A6247F320388EA1F8FE34EFF03FEE92F31";
    const HEX_OUT: &str = "789c4d9a5baf56d77586eff91588abf5495f9a35cf735a71a328bd68abdcb489";
    let out = qrc_decrypt(HEX_IN).expect("real qrc decrypt failed");
    assert_eq!(hex::encode(&out), HEX_OUT, "real QRC prefix decrypt bytes differ from TS");
    assert_eq!(&out[0..2], &[0x78, 0x9c], "decrypted real QRC must start with zlib header 78 9c");
}

// ============================ inflate 边界(占位阶段) ============================

#[test]
fn qrc_inflate_placeholder_returns_none() {
    // 占位实现:flate2 未进冻结的 Cargo.toml,恒 None(集成方按 doc 注释接线)
    assert!(qrc_inflate(&[0x78, 0x9c, 0x00]).is_none());
}

#[test]
fn decrypt_qrc_payload_decrypts_but_reports_inflate_unavailable() {
    // 解密阶段已字节级对拍;整链在 inflate 处显式报「依赖缺失」而非静默错值
    let err = decrypt_qrc_payload("0011223344556677").unwrap_err();
    assert!(
        err.contains("qrc_inflate unavailable"),
        "unexpected error message: {err}"
    );
    assert!(decrypt_qrc_payload("").is_err(), "empty hex must error");
    assert!(decrypt_qrc_payload("zzzz").is_err(), "invalid hex must error");
}

// ============================ extractLyricContent(TS 175-178) ============================

#[test]
fn extract_lyric_content_basic() {
    assert_eq!(
        extract_lyric_content(
            r#"<QrcInfos><Lyric_1 LyricType="1" LyricContent="hello world"/></QrcInfos>"#
        ),
        "hello world"
    );
    // 贪婪匹配:捕获终点是最后一个合法引号(其后为 \s*/?>)
    assert_eq!(
        extract_lyric_content(r#"<LyricContent="a"b"/>"#),
        r#"a"b"#
    );
    // 结尾引号后允许空白再 />
    assert_eq!(
        extract_lyric_content("<LyricContent=\"x\"  />"),
        "x"
    );
    // 无 LyricContent → 原样返回(TS 由逐行正则兜底)
    assert_eq!(extract_lyric_content("plain [0,100]text"), "plain [0,100]text");
}

// ============================ 真机联调(匿名,网易云) ============================

/// 触碰全局 cookie 状态的联调测试串行执行(共享 netease 模块级 cookie)。
static STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[tokio::test]
async fn live_netease_lyric_347230() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ly = bilimusic_lib::api::netease_lyric::get_netease_lyric(347230)
        .await
        .expect("get_netease_lyric request failed");
    let lrc = ly.get("lrc").and_then(Value::as_str).unwrap_or("");
    assert!(!lrc.is_empty(), "lrc empty for song 347230: {}", ly);
    let yrc_len = ly.get("yrc").and_then(Value::as_str).map(|s| s.len()).unwrap_or(0);
    let tlyric_len = ly
        .get("tlyric")
        .and_then(Value::as_str)
        .map(|s| s.len())
        .unwrap_or(0);
    println!(
        "live_netease_lyric_347230: lrc={}B yrc={}B tlyric={}B",
        lrc.len(),
        yrc_len,
        tlyric_len
    );
}

#[tokio::test]
async fn live_netease_lyrics_result_347230() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let result = bilimusic_lib::api::lyrics::get_netease_lyrics_result(347230, "晴天")
        .await
        .expect("get_netease_lyrics_result returned None");
    assert_eq!(
        result.get("provider").and_then(Value::as_str),
        Some("netease")
    );
    let lines = result
        .get("lines")
        .and_then(Value::as_array)
        .expect("lines missing");
    assert!(!lines.is_empty(), "lines empty");
    let first = &lines[0];
    assert!(
        first.get("timeMs").and_then(Value::as_i64).is_some(),
        "first line missing timeMs: {first}"
    );
    assert!(
        first.get("text").and_then(Value::as_str).map(|t| !t.is_empty()).unwrap_or(false),
        "first line missing text: {first}"
    );
    println!(
        "live_netease_lyrics_result_347230: {} lines, first = {}",
        lines.len(),
        first.get("text").and_then(Value::as_str).unwrap_or("")
    );
}
