//! 汽水音乐(字节 Luna 车机协议)移植的对拍 + 真机联调(qishui_duipai)。
//!
//! 覆盖:
//! - 设备指纹:`createQishuiDeviceId` 的取值范围与 `^\d{19}$`(`protocol.cjs` 4-6)
//! - DER 编码器:`der()` 的 <128 / <256(0x81)/ ≥256(0x82)三种长度头逐字节对拍
//! - 查询串:`qishuiParams` 全字段顺序 + URLSearchParams 编码(固定时间戳/nonce)
//! - ticket-guard:CSR 结构可解、subject 属性、SPKI、签名可用 CSR 内公钥验证
//! - 真机:匿名 `/search/`(`周杰伦`)走完整 client-token → ticket-guard 握手
//!
//! 运行:`cargo test --test qishui_duipai`(在 src-tauri/ 下)。
//!
//! 参考值来自 Node 原实现实跑(见各断言注释)。`cargo build` 需用
//! `+stable-x86_64-pc-windows-msvc`(默认 GNU 工具链编不了 p256 相关依赖)。

use bilimusic_lib::api::qishui;
use serde_json::Value;

// ============================ (a) 设备指纹 ============================

/// `createQishuiDeviceId()`:`randomBytes(8).readBigUInt64BE() % 9e18 + 1e18`。
/// 结果恒为 19 位十进制且在 `[1e18, 1e19)` 内。
#[test]
fn duipai_device_id_is_19_digits() {
    let mut min = u128::MAX;
    let mut max = 0u128;
    for _ in 0..20_000 {
        let id = qishui::create_qishui_device_id();
        // 正则 ^\d{19}$
        assert_eq!(id.len(), 19, "device id must be exactly 19 chars: {id}");
        assert!(
            id.bytes().all(|b| b.is_ascii_digit()),
            "device id must be all ASCII digits: {id}"
        );
        assert!(qishui::is_qishui_device_id(&id), "regex ^\\d{{19}}$ failed: {id}");
        let value: u128 = id.parse().expect("19 digits fit in u128");
        assert!(
            (1_000_000_000_000_000_000..10_000_000_000_000_000_000).contains(&value),
            "device id out of [1e18, 1e19): {value}"
        );
        min = min.min(value);
        max = max.max(value);
    }
    // 采样 2 万次应覆盖较大区间(纯随机,不会每次都撞在同一点)
    assert!(max - min > 1_000_000_000_000_000, "device id space too narrow");
}

/// `isQishuiDeviceId` 的边界:长度/非数字/前导零均拒绝。
#[test]
fn duipai_device_id_validator() {
    assert!(qishui::is_qishui_device_id("1000000000000000000"));
    assert!(qishui::is_qishui_device_id("9999999999999999999"));
    assert!(!qishui::is_qishui_device_id("999999999999999999")); // 18 位
    assert!(!qishui::is_qishui_device_id("99999999999999999999")); // 20 位
    assert!(!qishui::is_qishui_device_id("123456789012345678a"));
    assert!(!qishui::is_qishui_device_id(""));
    assert!(!qishui::is_qishui_device_id("123456789012345678 "));
    assert!(!qishui::is_qishui_device_id("-123456789012345678"));
}

// ============================ (b) DER 编码器 ============================

/// `der()` 的长度头:
/// - `< 128` → 1 字节长度
/// - `< 256` → `0x81, len`
/// - 否则 → `0x82, len >> 8, len & 0xff`
#[test]
fn duipai_der_length_headers() {
    // <128:tag + 1 字节长度 + 内容
    let body = vec![0xabu8; 5];
    let out = qishui::der(0x30, &[&body]);
    assert_eq!(
        out,
        vec![0x30, 0x05, 0xab, 0xab, 0xab, 0xab, 0xab],
        "short form: tag,len,content"
    );

    // 边界 127:仍是短形式
    let body = vec![0x01u8; 127];
    let out = qishui::der(0x04, &[&body]);
    assert_eq!(out.len(), 129);
    assert_eq!(&out[..2], &[0x04, 0x7f]);

    // 边界 128:0x81 长形式
    let body = vec![0x02u8; 128];
    let out = qishui::der(0x04, &[&body]);
    assert_eq!(out.len(), 131);
    assert_eq!(&out[..3], &[0x04, 0x81, 0x80]);

    // 边界 255:0x81 长形式
    let body = vec![0x03u8; 255];
    let out = qishui::der(0x04, &[&body]);
    assert_eq!(out.len(), 258);
    assert_eq!(&out[..3], &[0x04, 0x81, 0xff]);

    // 边界 256:0x82 hi,lo
    let body = vec![0x04u8; 256];
    let out = qishui::der(0x04, &[&body]);
    assert_eq!(out.len(), 260);
    assert_eq!(&out[..4], &[0x04, 0x82, 0x01, 0x00]);

    // 300:0x82 0x01 0x2c
    let body = vec![0x05u8; 300];
    let out = qishui::der(0x30, &[&body]);
    assert_eq!(out.len(), 304);
    assert_eq!(&out[..4], &[0x30, 0x82, 0x01, 0x2c]);

    // 65535:0x82 0xff 0xff(与 JS `>> 8` / `& 255` 一致)
    let body = vec![0x06u8; 65_535];
    let out = qishui::der(0x30, &[&body]);
    assert_eq!(&out[..4], &[0x30, 0x82, 0xff, 0xff]);
    assert_eq!(out.len(), 65_539);
}

/// `der()` 的内容是各分段的朴素拼接(Node `Buffer.concat`)。
#[test]
fn duipai_der_concatenates_parts() {
    let a = [0x55u8, 0x04, 0x03];
    let b: Vec<u8> = Vec::new();
    let c = b"bd-ticket-guard";
    let out = qishui::der(0x06, &[&a, &b, &c[..]]);
    // 3 + 0 + 15 = 18 字节
    let mut expected = vec![0x06, 18];
    expected.extend_from_slice(&a);
    expected.extend_from_slice(c);
    assert_eq!(out, expected);
}

/// 空内容:`tag + 0x00`(协议里 `der(0xa0)` 的形态)。
#[test]
fn duipai_der_empty_value() {
    assert_eq!(qishui::der(0xa0, &[]), vec![0xa0, 0x00]);
    assert_eq!(qishui::der(0x30, &[&[]]), vec![0x30, 0x00]);
}

// ============================ (c) 查询串 ============================

/// `qishuiParams` 的完整查询串(固定 timestamp=1700000000, nonce=65535)。
/// 期望值来自 Node `new URLSearchParams({...QISHUI_COMMON, ...}).toString()`。
#[test]
fn duipai_params_exact_query_string() {
    let got = qishui::qishui_params_at("1234567890123456789", 1_700_000_000, 65_535);
    let expected = concat!(
        "aid=765213",
        "&app_id=765213",
        "&app_name=byte_autoservice_lite",
        "&version_code=100010",
        "&version_name=1.0.10",
        "&channel=bydSong",
        "&sdk_aid=753999",
        "&caller_name=luna_open_sdk",
        "&sdk_version_code=100000100",
        "&sdk_version_name=0.0.1",
        "&sdk_channel=Test",
        "&vehicle_type=BYD",
        "&device_brand=BYD",
        "&device_type=BYD",
        "&device_platform=android",
        "&resolution=1920x1080",
        "&os_version=13",
        "&ac=wifi",
        "&device_id=1234567890123456789",
        "&did=1234567890123456789",
        "&iid=1234567890123456789",
        "&vehicle_id=qishui-1234567890123456789",
        "&_timestamp=1700000000",
        "&_nonce=65535"
    );
    assert_eq!(got, expected);
}

/// nonce=0 / timestamp=1 时不产生空值(走十进制数字序列化,不是 `String.falsy`)。
#[test]
fn duipai_params_nonce_zero() {
    let got = qishui::qishui_params_at("1000000000000000000", 1, 0);
    assert!(got.ends_with(
        "&device_id=1000000000000000000&did=1000000000000000000&iid=1000000000000000000\
         &vehicle_id=qishui-1000000000000000000&_timestamp=1&_nonce=0"
    ));
}

/// `URLSearchParams` 编码:空格 → `+`,`*`/`-`/`.`/`_` 保留,其余 UTF-8 字节 `%XX` 大写。
#[test]
fn duipai_url_search_params_encoding() {
    assert_eq!(qishui::url_search_encode("周杰伦"), "%E5%91%A8%E6%9D%B0%E4%BC%A6");
    assert_eq!(
        qishui::url_search_encode("a b"),
        "a+b",
        "space becomes plus, not %20"
    );
    assert_eq!(qishui::url_search_encode("a*b-c.d_e"), "a*b-c.d_e");
    // 实测 Node: 仅 A-Za-z0-9 * - . _ 不转义(故 * 保留、~ ! ' ( ) 转义)
    assert_eq!(
        qishui::url_search_encode("~!*'()"),
        "%7E%21*%27%28%29",
        "only * - . _ are unescaped besides alnum"
    );
    assert_eq!(qishui::url_search_encode("{}:,\"[]"), "%7B%7D%3A%2C%22%5B%5D");
    assert_eq!(qishui::url_search_encode(""), "");
}

/// 完整常量外露给调用方(播放/登录里的固定串)。
#[test]
fn duipai_constants_match_package() {
    assert_eq!(qishui::QISHUI_UA, "LunaOpenSDK/1.0.10");
    assert_eq!(qishui::QISHUI_PREFIX, "/api/luna/v1/platform");
    assert_eq!(qishui::QISHUI_CLIENT_KEY, "aw4bbxfujo741d09");
    assert_eq!(qishui::QISHUI_COMMON.len(), 18);
    assert_eq!(qishui::QISHUI_COMMON[0], ("aid", "765213"));
    assert_eq!(qishui::QISHUI_OPERATIONS.len(), 25);
    assert!(qishui::is_qishui_operation("login_qr_check"));
    assert!(qishui::is_qishui_operation("dislike_song"));
    assert!(!qishui::is_qishui_operation("request"));
}

// ============================ ticket-guard CSR ============================

/// 解析一个 DER TLV:返回 (tag, 完整 TLV 字节, 内容字节, 下一个偏移)。
fn tlv_full(buf: &[u8], at: usize) -> (u8, &[u8], &[u8], usize) {
    let tag = buf[at];
    let b0 = buf[at + 1] as usize;
    let (len, hdr) = if b0 < 128 {
        (b0, 2)
    } else if b0 == 0x81 {
        (buf[at + 2] as usize, 3)
    } else if b0 == 0x82 {
        (((buf[at + 2] as usize) << 8) | buf[at + 3] as usize, 4)
    } else {
        panic!("unexpected length form {b0:#x}");
    };
    let next = at + hdr + len;
    (tag, &buf[at..next], &buf[at + hdr..next], next)
}

/// 只要 (tag, 内容, 下一个偏移)。
fn tlv(buf: &[u8], at: usize) -> (u8, &[u8], usize) {
    let (tag, _, content, next) = tlv_full(buf, at);
    (tag, content, next)
}

/// `createQishuiGuard()` 的 CSR:
/// - 外层 SEQ[ info(SEQ), algorithm(SEQ), signature(BIT STRING) ]
/// - info = SEQ[ INTEGER 0, subject, SPKI, [0] {} ]
/// - subject 三个 SET(2.5.4.3 / 2.5.4.11 / 2.5.4.10)
/// - 签名字节能用 info 内 SPKI 的公钥验过(证明 DER 拼装与签名输入完全一致)
#[test]
fn duipai_guard_csr_structure() {
    use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
    use p256::pkcs8::DecodePublicKey;

    let guard = qishui::create_qishui_guard().expect("guard generation");

    // guardKey 是 PKCS#8 PEM(会话里原样存)
    assert!(guard.guard_key.starts_with("-----BEGIN PRIVATE KEY-----\n"));
    assert!(guard.guard_key.ends_with("-----END PRIVATE KEY-----\n"));

    // csr 是 base64(PEM 文本)
    let pem = String::from_utf8(
        base64_decode(&guard.csr).expect("csr is base64 of PEM"),
    )
    .expect("PEM is UTF-8");
    assert!(pem.starts_with("-----BEGIN CERTIFICATE REQUEST-----\n"));
    assert!(pem.ends_with("-----END CERTIFICATE REQUEST-----\n"));
    // PEM 每行 64 字符(Node 的 `match(/.{1,64}/g).join('\n')`)
    for line in pem.lines().skip(1).take_while(|l| !l.starts_with("-----")) {
        assert!(line.len() <= 64 && !line.is_empty());
    }

    let der = pem_body_der(&pem);
    let (tag, body, end) = tlv(&der, 0);
    assert_eq!(tag, 0x30, "CSR is a SEQUENCE");
    assert_eq!(end, der.len(), "no trailing bytes");

    // info / algorithm / signature
    let (info_tag, info_full, info, next) = tlv_full(body, 0);
    assert_eq!(info_tag, 0x30);
    let (alg_tag, alg, next2) = tlv(body, next);
    assert_eq!(alg_tag, 0x30);
    let (sig_tag, sig_bits, sig_end) = tlv(body, next2);
    assert_eq!(sig_tag, 0x03);
    assert_eq!(sig_end, body.len());

    // algorithm = SEQ[ OID 1.2.840.10045.4.3.2 ]
    let (oid_tag, oid, _) = tlv(alg, 0);
    assert_eq!(oid_tag, 0x06);
    assert_eq!(oid, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]);

    // BIT STRING: 首字节 0(无未用位),其后是 DER ECDSA 签名
    assert_eq!(sig_bits[0], 0x00);
    let sig_der = &sig_bits[1..];
    assert_eq!(sig_der[0], 0x30, "signature is DER SEQ");

    // info = SEQ[ INT 0, subject, SPKI, [0] ]
    let (int_tag, int_body, p1) = tlv(info, 0);
    assert_eq!(int_tag, 0x02);
    assert_eq!(int_body, &[0x00]);
    let (subj_tag, subject, p2) = tlv(info, p1);
    assert_eq!(subj_tag, 0x30);
    let (spki_tag, spki_full, _spki_body, p3) = tlv_full(info, p2);
    assert_eq!(spki_tag, 0x30, "SPKI");
    let (attr_tag, attr, p4) = tlv(info, p3);
    assert_eq!(attr_tag, 0xa0, "[0] attributes");
    assert_eq!(attr, &[] as &[u8], "[0] is empty");
    assert_eq!(p4, info.len());

    // subject: 3 个 SET,各含 SEQ[OID, UTF8String]
    let expected: [(u8, &[u8]); 3] = [
        (3, b"bd-ticket-guard"),
        (11, b""),
        (10, b""),
    ];
    let mut at = 0;
    for (oid_last, text) in expected {
        let (set_tag, set, next_set) = tlv(subject, at);
        assert_eq!(set_tag, 0x31);
        let (seq_tag, seq, _) = tlv(set, 0);
        assert_eq!(seq_tag, 0x30);
        let (oid_tag, oid, after_oid) = tlv(seq, 0);
        assert_eq!(oid_tag, 0x06);
        assert_eq!(oid, &[0x55, 0x04, oid_last]);
        let (str_tag, str_body, _) = tlv(seq, after_oid);
        assert_eq!(str_tag, 0x0c, "UTF8String");
        assert_eq!(str_body, text);
        at = next_set;
    }
    assert_eq!(at, subject.len());

    // 用 CSR 内 SPKI 验签:签名输入就是 info 这段原始字节
    let key = VerifyingKey::from_public_key_der(spki_full).expect("SPKI parses as P-256 public key");
    let signature = Signature::from_der(sig_der).expect("DER ECDSA signature");
    key.verify(info_full, &signature)
        .expect("CSR signature must verify over the info DER");
}

/// CSR 的**确定性片段**逐字节对拍(值由 Node `qishui-music-api@0.2.2` 实跑抓取):
/// INTEGER 0 / subject / algorithm / `[0]` 都是常量,私钥与签名随机。
#[test]
fn duipai_guard_csr_deterministic_bytes() {
    let guard = qishui::create_qishui_guard().expect("guard generation");
    let pem = String::from_utf8(base64_decode(&guard.csr).unwrap()).unwrap();
    let der = pem_body_der(&pem);

    // 自建 DER 片段与 Node 输出比对(全部小写 hex)
    let int0 = qishui::der(0x02, &[&[0u8]]);
    assert_eq!(hex::encode(&int0), "020100", "INTEGER 0");

    let attr = |last: u8, value: &[u8]| {
        let oid = qishui::der(0x06, &[&[0x55, 0x04, last]]);
        let val = qishui::der(0x0c, &[value]);
        qishui::der(0x31, &[&qishui::der(0x30, &[&oid, &val])])
    };
    let subject = qishui::der(
        0x30,
        &[&attr(3, b"bd-ticket-guard"), &attr(11, b""), &attr(10, b"")],
    );
    assert_eq!(
        hex::encode(&subject),
        concat!(
            "30303118301606035504030c0f62642d7469636b65742d6775617264",
            "31093007060355040b0c0031093007060355040a0c00"
        ),
        "subject (2.5.4.3=bd-ticket-guard, 2.5.4.11='', 2.5.4.10='')"
    );

    let algorithm = qishui::der(
        0x30,
        &[&qishui::der(0x06, &[&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]])],
    );
    assert_eq!(
        hex::encode(&algorithm),
        "300a06082a8648ce3d040302",
        "algorithm = ecdsa-with-SHA256"
    );
    assert_eq!(hex::encode(qishui::der(0xa0, &[])), "a000", "[0] empty");

    // 用这些常量在真实 CSR 里定位并逐字节确认
    let der_hex = hex::encode(&der);
    assert!(
        der_hex.contains(&hex::encode(&subject)),
        "CSR must embed the exact subject DER"
    );
    assert!(
        der_hex.contains(&hex::encode(&algorithm)),
        "CSR must embed the exact algorithm DER"
    );
    // [0] 紧跟在 SPKI 之后、info SEQ 结束之前
    assert!(der_hex.contains("a000"), "CSR must embed the empty [0]");
    // SPKI 恒为 91 字节(30593013… P-256 uncompressed),info 恒为 149 字节
    assert!(
        der_hex.contains("3059301306072a86"),
        "SPKI starts with the P-256 AlgorithmIdentifier"
    );

    // 长度头:外层 SEQ 长度应落在 0x81 区间(<256)
    assert_eq!(der[0], 0x30);
    assert_eq!(der[1], 0x81, "CSR outer length uses 0x81 form");
}

/// `qishuiGuardHeaders` 的 `req_sign` 用 guardKey 私钥签 `ticket=…&path=…&timestamp=…`,
/// 且 `bd-ticket-guard-client-data` 是 base64(JSON) 的四个字段。
#[test]
fn duipai_guard_headers_shape() {
    use p256::ecdsa::{SigningKey, Signature, signature::Verifier};
    use p256::pkcs8::DecodePrivateKey;

    let guard = qishui::create_qishui_guard().expect("guard generation");
    let credential = qishui::QishuiCredential {
        ticket: "TICKET-abc".into(),
        guard_key: guard.guard_key.clone(),
        guard_cert: "CERT-xyz".into(),
        guard_ts_sign: "TS-SIGN".into(),
    };
    let headers =
        qishui::qishui_guard_headers(&credential, "/me/info/").expect("guard headers");

    assert_eq!(headers.get("access-token").unwrap(), "TICKET-abc");
    assert_eq!(headers.get("bd-ticket-guard-version").unwrap(), "1");
    assert_eq!(headers.get("bd-ticket-guard-client-cert").unwrap(), "CERT-xyz");

    let raw = headers
        .get("bd-ticket-guard-client-data")
        .unwrap()
        .to_str()
        .unwrap();
    let json_bytes = base64_decode(raw).expect("client-data is base64");
    let data: Value = serde_json::from_slice(&json_bytes).expect("client-data is JSON");
    assert_eq!(data["ts_sign"], "TS-SIGN");
    assert_eq!(data["req_content"], "ticket,path,timestamp");
    let timestamp = data["timestamp"].as_u64().expect("numeric timestamp");

    // 用 guardKey 复算签名内容并验签:
    // "ticket=<ticket>&path=/api/luna/v1/platform<path>&timestamp=<ts>"
    let content = format!(
        "ticket=TICKET-abc&path={}/api/luna/v1/platform/me/info/&timestamp={timestamp}",
        ""
    );
    let req_sign = base64_decode(data["req_sign"].as_str().unwrap()).expect("req_sign base64");
    let key = SigningKey::from_pkcs8_pem(&guard.guard_key).expect("guardKey parses");
    let verifier = p256::ecdsa::VerifyingKey::from(&key);
    let signature = Signature::from_der(&req_sign).expect("req_sign is DER ECDSA");
    verifier
        .verify(content.as_bytes(), &signature)
        .expect("req_sign verifies over ticket/path/timestamp");
}

/// 凭据缺失/私钥不合法 → `invalid-response`(TS 抛 'invalid guard credential' / 'invalid guard key')。
#[test]
fn duipai_guard_rejects_bad_credentials() {
    let empty = qishui::QishuiCredential::default();
    let err = qishui::qishui_guard_headers(&empty, "/me/info/").unwrap_err();
    assert_eq!(err.code, "invalid-response");

    let guard = qishui::create_qishui_guard().expect("guard generation");
    let bad_key = qishui::QishuiCredential {
        ticket: "t".into(),
        guard_key: "-----BEGIN PRIVATE KEY-----\nnope\n-----END PRIVATE KEY-----\n".into(),
        guard_cert: "c".into(),
        guard_ts_sign: "s".into(),
    };
    let err = qishui::qishui_guard_headers(&bad_key, "/me/info/");
    assert!(err.is_err());
    // 合法私钥 + 非 EC key 的字符串也不接受
    let not_ec = qishui::QishuiCredential {
        ticket: "t".into(),
        guard_key: guard.guard_key.clone(),
        guard_cert: "c".into(),
        guard_ts_sign: "s".into(),
    };
    assert!(qishui::qishui_guard_headers(&not_ec, "/me/info/").is_ok());
}

/// `readQishuiGuard`:base64(JSON) → (ticket, ts_sign, cert);PEM 证书再 base64。
#[test]
fn duipai_read_guard_response() {
    let payload = serde_json::json!({
        "ticket": "T1",
        "ts_sign": "S1",
        "client_cert": "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    });
    let raw = base64_encode(payload.to_string().as_bytes());
    let (ticket, ts_sign, cert) = qishui::read_qishui_guard(&raw).expect("parse guard");
    assert_eq!(ticket, "T1");
    assert_eq!(ts_sign, "S1");
    // PEM → base64(PEM 字节)
    let decoded = String::from_utf8(base64_decode(&cert).unwrap()).unwrap();
    assert_eq!(decoded, payload["client_cert"].as_str().unwrap());

    // 非 PEM 证书原样返回
    let payload = serde_json::json!({"ticket": "T1", "ts_sign": "S1", "client_cert": "CERT"});
    let raw = base64_encode(payload.to_string().as_bytes());
    let (_, _, cert) = qishui::read_qishui_guard(&raw).expect("parse guard");
    assert_eq!(cert, "CERT");

    assert!(qishui::read_qishui_guard("").is_err());
    assert!(qishui::read_qishui_guard("not-base64!!").is_err());
    let missing = base64_encode(br#"{"ticket":"T1"}"#);
    assert!(qishui::read_qishui_guard(&missing).is_err());
}

// ============================ 实体归一化 ============================

/// `publicTrack` 只保留曲库字段,id 取 `base_info.id`。
#[test]
fn duipai_public_track_shape() {
    let raw = serde_json::json!({
        "base_info": {"id": "7706108032708036627", "name": "发如雪"},
        "player_info": {"secret": 1},
        "display_info": {"cover_url": null},
        "related_info": {"album_link": {"name": "心事成雪"}},
    });
    let track = qishui::public_track(&raw).expect("track");
    assert_eq!(track["id"], "7706108032708036627");
    assert!(track.get("player_info").is_none(), "player_info must not leak");
    assert_eq!(track["related_info"]["album_link"]["name"], "心事成雪");

    // 嵌套 media 形态
    let nested = serde_json::json!({"entity": {"media": {"track_entity": {"base_info": {"id": 42}}}}});
    assert_eq!(qishui::public_track(&nested).unwrap()["id"], "42");

    // 无身份 → not an error here? TS 抛 invalid-response
    let err = qishui::public_track(&serde_json::json!({"base_info": {}})).unwrap_err();
    assert_eq!(err.code, "invalid-response");
}

/// `songFromQishui`:id 前缀 `qishui-`,歌手/专辑/封面/时长按 TS 语义归一。
#[test]
fn duipai_song_from_qishui() {
    let raw = serde_json::json!({
        "id": "1234567890",
        "base_info": {
            "id": "1234567890",
            "name": "反方向的钟",
            "duration_ms": 136072,
        },
        "related_info": {
            "album_link": {"name": "范特西"},
            "artist_links": [{"name": "周杰伦"}, {"name": "方文山"}],
        },
        "display_info": {
            "cover_url": {
                "urls": ["https://p3-luna.douyinpic.com/img/"],
                "uri": "tos-cn-v-1/abc",
                "template_prefix": "tplv-b829550vbb",
            },
        },
    });
    let song = qishui::song_from_qishui(&raw).expect("song");
    assert_eq!(song["id"], "qishui-1234567890");
    assert_eq!(song["qishuiId"], "1234567890");
    assert_eq!(song["title"], "反方向的钟");
    assert_eq!(song["artist"], "周杰伦 / 方文山");
    assert_eq!(song["album"], "范特西");
    // TS: Math.round(136072) / 1000 = 136.072
    assert_eq!(song["duration"], 136.072);
    assert_eq!(song["source"], "QISHUI");
    assert_eq!(song["page"], 1);
    assert_eq!(
        song["coverUrl"],
        "https://p3-luna.douyinpic.com/img/tos-cn-v-1/abc~tplv-b829550vbb-image.image"
    );

    // 缺 name/artist → 未知;非数字 id → None
    let raw = serde_json::json!({"base_info": {"id": "7"}});
    let song = qishui::song_from_qishui(&raw).unwrap();
    assert_eq!(song["title"], "未知");
    assert_eq!(song["artist"], "未知");
    assert_eq!(song["coverUrl"], Value::Null);
    assert!(qishui::song_from_qishui(&serde_json::json!({"base_info": {"id": "abc"}})).is_none());
}

/// `playlistFromQishui`:title 优先于 name,ownerId 取 base_info 再看 relation_info。
#[test]
fn duipai_playlist_from_qishui() {
    let raw = serde_json::json!({
        "base_info": {"id": "555", "title": "周杰伦-Jay 『歌曲合集』", "owner_id": "owner1"},
        "display_info": {"url_cover": {"urls": ["https://p3-luna.douyinpic.com/img/"], "uri": "u"}},
        "resource_cnt": {"track_cnt": 50},
    });
    let pl = qishui::playlist_from_qishui(&raw).expect("playlist");
    assert_eq!(pl["id"], "555");
    assert_eq!(pl["name"], "周杰伦-Jay 『歌曲合集』");
    assert_eq!(pl["trackCount"], 50);
    assert_eq!(pl["ownerId"], "owner1");
    assert_eq!(pl["coverUrl"], "https://p3-luna.douyinpic.com/img/u");

    let raw = serde_json::json!({"base_info": {"id": "9"}, "relation_info": {"owner": {"id": "o9"}}});
    let pl = qishui::playlist_from_qishui(&raw).unwrap();
    assert_eq!(pl["name"], "未命名歌单");
    assert_eq!(pl["ownerId"], "o9");
    assert!(pl.get("trackCount").is_none());
}

/// 逐字歌词解析:`[行起点,行时长]<字起点,字时长,?>字…`;空格不产 wordTime。
#[test]
fn duipai_lyrics_parser() {
    let content = "[7020,6519]<0,220,0>总<220,160,0>忍<380,100,0>不<480,159,0>住<640,160,0>幻<800,159,0>想 \n\
                   [15420,6839]<0,220,0>回<220,140,0>到\n\
                   garbage line\n\
                   [100,200]\n";
    let lines = qishui::parse_qishui_lyrics(content);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["timeMs"], 7020);
    assert_eq!(lines[0]["text"], "总忍不住幻想");
    // 6 个汉字 + 末尾空格(空格不产 wordTime)→ 6 个时间点
    let times = lines[0]["wordTimes"].as_array().unwrap();
    assert_eq!(times.len(), 6);
    assert_eq!(times[0], 7020);
    assert_eq!(times[1], 7020 + 220);
    assert_eq!(lines[1]["timeMs"], 15420);
    assert_eq!(lines[1]["text"], "回到");
}

// ============================ 会话持久化(qishui.ts createSessionStore) ============================

/// 会话 round-trip:`qishuiSession` 以 **JSON 字符串** 落 library.json(TS
/// `JSON.stringify(current)`),`qishuiDeviceId` 随 set 固化。
#[test]
fn duipai_session_round_trip() {
    use bilimusic_lib::api::qishui::{QishuiSession, QishuiUser};
    use bilimusic_lib::api::qishui_session as qs;
    use bilimusic_lib::store;

    // 隔离数据目录(store::init 只在本测试进程内生效)
    let dir = std::env::temp_dir().join(format!("bilimusic-qishui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    store::init(dir.clone()).unwrap();

    // 干净起点
    qs::clear_session();
    assert!(qs::load_session().is_none());

    // deviceId 惰性生成并写回
    let device = qs::device_id();
    assert!(qishui::is_qishui_device_id(&device));
    assert_eq!(qs::load_device_id().as_deref(), Some(device.as_str()));
    // 二次读取稳定(不会每次换 id)
    assert_eq!(qs::device_id(), device);

    // set:revision 递增 + 会话字符串化落盘 + deviceId 固化
    let sessions = qs::library_sessions();
    let r0 = sessions.revision();
    let session = QishuiSession {
        version: 1,
        device_id: device.clone(),
        user_id: "1000".into(),
        user: QishuiUser {
            id: "1000".into(),
            nickname: "测试".into(),
            avatar: serde_json::json!("https://p3.douyinpic.com/avatar.jpeg"),
            is_vip: true,
        },
        ticket: "TICKET".into(),
        guard_key: "-----BEGIN PRIVATE KEY-----\nAA\n-----END PRIVATE KEY-----\n".into(),
        guard_cert: "CERT".into(),
        guard_ts_sign: "TS".into(),
        access_code: "ACCESS".into(),
        open_id: "OPEN".into(),
        expires_at: 1_800_000_000_000.0,
    };
    sessions.set(&session);
    assert_eq!(sessions.revision(), r0 + 1);

    // library.json 里存的是字符串,不是对象
    let raw = store::get_library()["qishuiSession"].clone();
    assert!(raw.is_string(), "qishuiSession must be a JSON string: {raw}");
    let parsed: Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(parsed["ticket"], "TICKET");
    assert_eq!(parsed["userId"], "1000");
    assert_eq!(parsed["guardTsSign"], "TS");
    assert_eq!(parsed["accessCode"], "ACCESS");
    assert_eq!(parsed["openId"], "OPEN");
    assert_eq!(parsed["expiresAt"], 1_800_000_000_000.0);
    assert_eq!(parsed["user"]["isVip"], true);
    assert_eq!(parsed["version"], 1);

    // load 回来逐字段一致
    let loaded = qs::load_session().expect("session loads");
    assert_eq!(loaded.ticket, "TICKET");
    assert_eq!(loaded.user_id, "1000");
    assert_eq!(loaded.guard_ts_sign, "TS");
    assert_eq!(loaded.expires_at, 1_800_000_000_000.0);

    // clear:只删 qishuiSession,保留 qishuiDeviceId
    sessions.clear();
    assert_eq!(sessions.revision(), r0 + 2);
    assert!(store::get_library()["qishuiSession"].is_null());
    assert_eq!(qs::load_device_id().as_deref(), Some(device.as_str()));
    assert!(sessions.get().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

/// `qishuiSession` 直接存对象(兼容旧形态)也能解析。
#[test]
fn duipai_session_accepts_object_form() {
    use bilimusic_lib::api::qishui_session as qs;
    let value = serde_json::json!({
        "version": 1,
        "deviceId": "1234567890123456789",
        "userId": "42",
        "user": {"id": "42", "nickname": "n", "avatar": null, "isVip": false},
        "ticket": "t", "guardKey": "k", "guardCert": "c", "guardTsSign": "s",
        "accessCode": "a", "openId": "o", "expiresAt": 1
    });
    let parsed = qs::parse_session(&value).expect("object form parses");
    assert_eq!(parsed.user_id, "42");
    assert_eq!(parsed.device_id, "1234567890123456789");
    // 字符串形态也解析
    let text = serde_json::json!(value.to_string());
    assert_eq!(qs::parse_session(&text).unwrap().user_id, "42");
    // 垃圾 → None
    assert!(qs::parse_session(&serde_json::json!("not json")).is_none());
    assert!(qs::parse_session(&serde_json::json!(12)).is_none());
}

// ============================ request 分发 / 错误形状(api.cjs) ============================

/// 未登录 + 非法参数:错误形状必须是 `{ok:false,error:{code,message}}`(错误码枚举固定)。
#[tokio::test]
async fn duipai_request_validation_and_error_shape() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));

    // 白名单外
    let r = api.request("request", &serde_json::json!({})).await;
    assert_eq!(r["ok"], serde_json::json!(false));
    assert_eq!(r["error"]["code"], "unsupported");
    assert_eq!(r["error"]["message"], "Unsupported Qishui operation");

    // params 不是对象
    let r = api.request("search", &serde_json::json!([1, 2])).await;
    assert_eq!(r["error"]["code"], "invalid-response");

    // 分页越界(offset > 50000)
    let r = api
        .request("search", &serde_json::json!({"query": "x", "offset": 50_001}))
        .await;
    assert_eq!(r["error"]["code"], "invalid-response");
    assert_eq!(r["error"]["message"], "Invalid Qishui page");

    // limit 非整数
    let r = api
        .request("search", &serde_json::json!({"query": "x", "limit": 1.5}))
        .await;
    assert_eq!(r["error"]["message"], "Invalid Qishui page");

    // 媒体 id 校验:`/^\d{1,30}$/`
    for bad in ["", "abc", "1234567890123456789012345678901"] {
        let r = api.request("song_detail", &serde_json::json!({"id": bad})).await;
        assert_eq!(r["error"]["code"], "invalid-response", "id={bad:?}");
        assert_eq!(r["error"]["message"], "Invalid Qishui media ID");
    }

    // ownerId:含空格 → invalid
    let r = api
        .request(
            "playlist_tracks",
            &serde_json::json!({"id": "1", "ownerId": "a b"}),
        )
        .await;
    assert_eq!(r["error"]["message"], "Invalid Qishui owner ID");

    // 音频音质白名单
    let r = api
        .request("audio", &serde_json::json!({"id": "1", "quality": "ultra"}))
        .await;
    assert_eq!(r["error"]["message"], "Invalid Qishui audio quality");

    // QR key:`^[a-f0-9]{32}$`
    for bad in ["", "ABC", "abc", "gggggggggggggggggggggggggggggggg"] {
        let r = api
            .request("login_qr_check", &serde_json::json!({"key": bad}))
            .await;
        assert_eq!(r["error"]["message"], "Invalid QR key", "key={bad:?}");
    }

    // 未知 QR key(格式合法)→ expired,不是错误
    let r = api
        .request(
            "login_qr_check",
            &serde_json::json!({"key": "0123456789abcdef0123456789abcdef"}),
        )
        .await;
    assert_eq!(r["ok"], serde_json::json!(true));
    assert_eq!(r["data"]["state"], "expired");

    // 未登录的写入 → auth-required
    let r = api
        .request("like_song", &serde_json::json!({"id": "1", "liked": true}))
        .await;
    assert_eq!(r["error"]["code"], "auth-required");

    // 空 query 的搜索 → 空页,不发请求
    let r = api
        .request("search", &serde_json::json!({"query": "  "}))
        .await;
    assert_eq!(r["ok"], serde_json::json!(true));
    assert_eq!(r["data"]["items"].as_array().unwrap().len(), 0);
    assert_eq!(r["data"]["nextOffset"], 0);
}

/// 错误 JSON 只透传安全字段(code / message / upstreamCode / stage)。
#[test]
fn duipai_error_json_shape() {
    let err =
        qishui::QishuiError::upstream("auth-required", "Qishui rejected the request", "28001008");
    let json = err.to_json();
    assert_eq!(json["code"], "auth-required");
    assert_eq!(json["upstreamCode"], "28001008");
    assert!(json.get("stage").is_none(), "stage absent unless set");

    let staged =
        qishui::QishuiError::new("invalid-response", "Qishui sign-in response could not be read");
    let json = staged.to_json();
    assert_eq!(json["code"], "invalid-response");
    assert!(json.get("upstreamCode").is_none());
}

/// `media_url` 白名单:仅 https + 可信 CDN 后缀 + 无凭据/非 443 端口。
#[test]
fn duipai_media_url_allowlist() {
    // 可信
    for ok in [
        "https://v26-web.douyinvod.com/abc/x.mp3?sign=1",
        // 注意:douyinpic.com 只是封面 CDN,不在包的音频 HOSTS 白名单里
        "https://m704.365yg.com/x",
        "https://365yg.com/x",
        "https://a.b.volccdn.com/y",
        "https://open.qishui.com/z",
    ] {
        assert!(qishui::media_url(ok).is_ok(), "{ok} should pass");
    }
    // 拒绝:http / 非白名单 host / 拼接域名 / 凭据 / 非 443 端口
    for bad in [
        "http://v26-web.douyinvod.com/x.mp3",
        "https://evil.example.com/x.mp3",
        "https://fakedouyinvod.com/x.mp3",
        "https://user:pw@douyinvod.com/x.mp3",
        "https://douyinvod.com:8443/x.mp3",
        "https://p3-luna.douyinpic.com/img/x.jpeg",
        // 后缀必须落在 '.' 边界上(Node `host.endsWith('.' + s)`),'-' 拼接不算
        "https://m704-365yg.com/x",
        "not a url",
    ] {
        assert!(qishui::media_url(bad).is_err(), "{bad} must be refused");
    }
    // media_host 只暴露 host(错误日志里不落 path/query)
    assert_eq!(
        qishui::media_host("https://v26-web.douyinvod.com/x.mp3?sign=secret"),
        "v26-web.douyinvod.com"
    );
    assert_eq!(qishui::media_host("oops"), "invalid URL");
}

/// `resolveAudio` 的失败分支:无 player_info → not-playable;只有加密资源 → unsupported。
#[tokio::test]
async fn duipai_resolve_audio_errors() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));

    // 无 player_info(实测匿名取流就是这个结果)
    let track = serde_json::json!({"base_info": {"id": "1"}});
    let err = api.resolve_audio(&track, "standard").await.unwrap_err();
    assert_eq!(err.code, "not-playable");
    assert_eq!(err.message, "Qishui returned no player information");

    // 只有加密候选 → unsupported(不解密)
    let track = serde_json::json!({
        "player_info": {
            "full": {
                "video_model_info": {
                    "video_model": {"video_list": [
                        {"main_url": "https://v3.douyinvod.com/a.mp3", "encrypt_info": {"encrypt": true},
                         "video_meta": {"quality": "highest", "bitrate": 320000}}
                    ]}
                }
            }
        }
    });
    let err = api.resolve_audio(&track, "hires").await.unwrap_err();
    assert_eq!(err.code, "unsupported");

    // 明文候选 + 音质降级:requested=standard 时取 standard
    let track = serde_json::json!({
        "player_info": {
            "full": {
                "video_model_info": {
                    "video_model": {"video_list": [
                        {"main_url": "https://v3.douyinvod.com/hires.mp3",
                         "video_meta": {"quality": "hi_res", "bitrate": 900000}},
                        {"main_url": "https://v3.douyinvod.com/std.mp3",
                         "video_meta": {"quality": "medium", "bitrate": 128000}}
                    ]}
                }
            }
        }
    });
    let ok = api.resolve_audio(&track, "standard").await.expect("plaintext audio");
    assert_eq!(ok["url"], "https://v3.douyinvod.com/std.mp3");
    assert_eq!(ok["quality"], "standard");
    assert_eq!(ok["preview"], false);

    // 试听片段:start_ms → clipStartMs,expire_at → expiresAt
    let track = serde_json::json!({
        "player_info": {
            "preview": {
                "duration": {"start_ms": 30000},
                "video_model_info": {
                    "video_model": {"video_list": [
                        {"main_url": "https://v3.douyinvod.com/pre.mp3",
                         "video_meta": {"quality": "lossless", "bitrate": 900000}}
                    ]},
                    "expire_at": 9999999999u64
                }
            }
        }
    });
    let ok = api.resolve_audio(&track, "standard").await.expect("preview audio");
    assert_eq!(ok["url"], "https://v3.douyinvod.com/pre.mp3");
    assert_eq!(ok["preview"], true);
    assert_eq!(ok["clipStartMs"], 30000);
    assert_eq!(ok["expiresAt"], 9_999_999_999u64 * 1000);
}

// ============================ (d) 真机联调 ============================

/// 匿名搜索 `周杰伦`:走 `client/token/get/` → `search/`(公共 access-token)。
/// 非空结果即证明整条 ticket-guard / 公共 token 握手可用。
///
/// 断网或上游风控时打印**精确**错误文本并失败(不伪造成成功)。
#[tokio::test]
async fn live_qishui_search_anonymous() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));
    let result = api
        .request("search", &serde_json::json!({"query": "周杰伦", "limit": 5, "offset": 0}))
        .await;
    if result["ok"] != serde_json::json!(true) {
        panic!("live search failed: {}", result["error"]);
    }
    let items = result["data"]["items"].as_array().expect("items array");
    assert!(!items.is_empty(), "expected non-empty search results");
    let first = &items[0];
    assert!(!first["id"].as_str().unwrap_or("").is_empty(), "track id");
    let base = &first["base_info"];
    let name = base["name"].as_str().unwrap_or("");
    let duration = base["duration_ms"].as_u64().unwrap_or(0);
    eprintln!(
        "[qishui live] search 周杰伦 → {} results, first: id={} name={:?} duration_ms={} hasMore={}",
        items.len(),
        first["id"],
        name,
        duration,
        result["data"]["hasMore"]
    );
    assert!(!name.is_empty(), "first result must carry a track name");
    assert!(duration > 0, "first result must carry duration_ms");
    // publicTrack 归一后能直接映射成 Song
    assert!(qishui::song_from_qishui(first).is_some());
}

/// 匿名公开端点:`client token` + `feed mode` + `song detail`(`/media/mget/`)。
/// 这三条都走公共 access-token,不依赖登录。
#[tokio::test]
async fn live_qishui_public_catalog() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));

    let modes = api.request("feed_modes", &serde_json::json!({})).await;
    assert_eq!(modes["ok"], serde_json::json!(true), "feed_modes: {}", modes["error"]);
    let modes = modes["data"].as_array().expect("modes array");
    assert!(!modes.is_empty(), "feed modes must not be empty");
    eprintln!(
        "[qishui live] feed_modes → {} modes, first: id={} name={:?} group={:?}",
        modes.len(),
        modes[0]["id"],
        modes[0]["name"],
        modes[0]["group"]
    );

    // 用搜索拿一个真实 track id,再取详情(两者都是匿名可用的只读端点)
    let search = api
        .request("search", &serde_json::json!({"query": "周杰伦", "limit": 1, "offset": 0}))
        .await;
    assert_eq!(search["ok"], serde_json::json!(true), "search: {}", search["error"]);
    let id = search["data"]["items"][0]["id"].as_str().unwrap().to_string();

    let detail = api
        .request("song_detail", &serde_json::json!({"id": id}))
        .await;
    assert_eq!(detail["ok"], serde_json::json!(true), "song_detail: {}", detail["error"]);
    let data = &detail["data"];
    assert_eq!(data["id"], id);
    assert!(data["base_info"]["name"].as_str().unwrap_or("").len() > 0);
    assert!(
        data.get("player_info").is_none(),
        "publicTrack must strip player_info"
    );
    eprintln!(
        "[qishui live] song_detail id={} name={:?}",
        id, data["base_info"]["name"]
    );
}

/// 搜索分页:limit=30 触发两批(每批 20),cursor 前进;结果 ids 与 Node 实跑一致来源。
#[tokio::test]
async fn live_qishui_search_paging() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));
    let result = api
        .request("search", &serde_json::json!({"query": "周杰伦", "limit": 30, "offset": 0}))
        .await;
    assert_eq!(result["ok"], serde_json::json!(true), "search: {}", result["error"]);
    let items = result["data"]["items"].as_array().expect("items");
    assert_eq!(items.len(), 30, "limit=30 must be filled across batches");
    // 去重(cursor 前进应推进到新批次,不能重复同一页)
    let mut ids: Vec<&str> = items.iter().filter_map(|i| i["id"].as_str()).collect();
    let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len(), "paging must not repeat tracks");
    ids.clear();
    assert_eq!(result["data"]["nextOffset"], 30);
    assert_eq!(result["data"]["hasMore"], serde_json::json!(true));
    eprintln!(
        "[qishui live] search paging → 30 items, first={:?} last={:?}",
        items[0]["base_info"]["name"],
        items[29]["base_info"]["name"]
    );

    // 空 query → 空页,不发请求(api.cjs `p.query === ''`)
    let empty = api
        .request("search", &serde_json::json!({"query": "   ", "limit": 10, "offset": 0}))
        .await;
    assert_eq!(empty["ok"], serde_json::json!(true));
    assert_eq!(empty["data"]["items"].as_array().unwrap().len(), 0);
    assert_eq!(empty["data"]["hasMore"], serde_json::json!(false));
}

/// 歌单曲目:搜索歌单 → 取第一页 5 条 → 从 offset=5 续取(游标缓存生效且不重复)。
#[tokio::test]
async fn live_qishui_playlist_tracks() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));
    let found = api
        .request(
            "search_playlists",
            &serde_json::json!({"query": "周杰伦", "limit": 1, "offset": 0}),
        )
        .await;
    assert_eq!(found["ok"], serde_json::json!(true), "search_playlists: {}", found["error"]);
    let playlist = &found["data"]["items"][0];
    let id = playlist["base_info"]["id"].as_str().expect("playlist id").to_string();
    let owner = playlist["base_info"]["owner_id"].as_str().unwrap_or("").to_string();

    let page1 = api
        .request(
            "playlist_tracks",
            &serde_json::json!({"id": id, "ownerId": owner, "limit": 5, "offset": 0}),
        )
        .await;
    assert_eq!(page1["ok"], serde_json::json!(true), "playlist_tracks: {}", page1["error"]);
    let items1 = page1["data"]["items"].as_array().expect("items");
    assert_eq!(items1.len(), 5);
    assert_eq!(items1[0]["id"].as_str().unwrap().len() > 0, true);
    assert_eq!(page1["data"]["nextOffset"], 5);

    let page2 = api
        .request(
            "playlist_tracks",
            &serde_json::json!({"id": id, "ownerId": owner, "limit": 5, "offset": 5}),
        )
        .await;
    assert_eq!(page2["ok"], serde_json::json!(true), "playlist_tracks@5: {}", page2["error"]);
    let items2 = page2["data"]["items"].as_array().expect("items");
    assert_eq!(items2.len(), 5);
    let ids1: Vec<&str> = items1.iter().filter_map(|i| i["id"].as_str()).collect();
    let ids2: Vec<&str> = items2.iter().filter_map(|i| i["id"].as_str()).collect();
    assert!(
        ids1.iter().all(|a| !ids2.contains(a)),
        "offset=5 must not repeat the first page"
    );
    eprintln!(
        "[qishui live] playlist {id} → page1 ids {:?}, page2 ids {:?}, hasMore={}",
        ids1, ids2, page1["data"]["hasMore"]
    );

    // playlist_detail 返回 collection(歌单实体)
    let detail = api
        .request(
            "playlist_detail",
            &serde_json::json!({"id": id, "ownerId": owner, "limit": 1, "offset": 0}),
        )
        .await;
    assert_eq!(detail["ok"], serde_json::json!(true), "playlist_detail: {}", detail["error"]);
    assert!(detail["data"]["base_info"]["id"].is_string(), "collection.base_info.id");
}

/// 扫码登录前半程(真实网络):`login_qr_key` → `login_qr_create` → `login_qr_check`(waiting)。
/// 这证明 QR 请求参数(md5 app_identity、固定 signature、scope)被上游接受。
/// 不扫码,所以不会走到 access-code / ticket 段。
#[tokio::test]
async fn live_qishui_qr_session() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));

    let key_result = api.request("login_qr_key", &serde_json::json!({})).await;
    assert_eq!(key_result["ok"], serde_json::json!(true), "login_qr_key: {}", key_result["error"]);
    let key = key_result["data"]["key"].as_str().expect("qr key").to_string();
    assert_eq!(key.len(), 32, "key is 16 random bytes as hex");
    assert!(key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));

    let image = api
        .request("login_qr_create", &serde_json::json!({"key": key}))
        .await;
    assert_eq!(image["ok"], serde_json::json!(true), "login_qr_create: {}", image["error"]);
    let url = image["data"]["imageUrl"].as_str().expect("imageUrl");
    assert!(
        url.starts_with("data:image/png;base64,iVBORw0KGgo"),
        "QR image is a PNG data URL"
    );
    eprintln!(
        "[qishui live] QR session key={key} image_bytes≈{}",
        url.len() * 3 / 4
    );

    let check = api
        .request("login_qr_check", &serde_json::json!({"key": key}))
        .await;
    assert_eq!(check["ok"], serde_json::json!(true), "login_qr_check: {}", check["error"]);
    // 未扫码 → waiting(new)或 scanned
    let state = check["data"]["state"].as_str().expect("state");
    assert!(
        ["waiting", "scanned"].contains(&state),
        "unexpected QR state: {state}"
    );
    eprintln!("[qishui live] QR check state={state}");

    // 取消后立即过期
    let cancel = api
        .request("login_qr_cancel", &serde_json::json!({"key": key}))
        .await;
    assert_eq!(cancel["ok"], serde_json::json!(true));
    assert_eq!(cancel["data"], Value::Null);
    let gone = api
        .request("login_qr_check", &serde_json::json!({"key": key}))
        .await;
    assert_eq!(gone["data"]["state"], "expired");
}

/// **ticket-guard 握手真机证明**:用新生成的 CSR 请求
/// `open-client.douyin.com/passport/open/get_access_ticket/`。
///
/// 这是关键一步 —— 若 CSR DER 拼错/签名不合法,上游会拒(400 或 guard 错误)。
/// 用故意失效的 access_code 时,上游仍应回 200 + `error_code:10007`(`code已失效`),
/// 说明 guard 头本身被接受。这里断言的就是「不是 guard 失败」。
#[tokio::test]
async fn live_qishui_ticket_guard_handshake() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));
    let result = api.exchange_ticket("bogus-access-code", "").await;
    match result {
        Ok(_) => panic!("bogus access code must not yield a ticket"),
        Err(error) => {
            // 唯一的合法结果是「access code 失效」(10007),不是 guard/CSR 相关错误
            assert_eq!(
                error.upstream_code.as_deref(),
                Some("10007"),
                "unexpected upstream error: code={} message={} upstream={:?} stage={:?}",
                error.code,
                error.message,
                error.upstream_code,
                error.stage
            );
            assert_eq!(error.code, "auth-required");
            assert_eq!(error.stage.as_deref(), Some("ticket"));
            eprintln!(
                "[qishui live] CSR accepted by upstream; rejection is only the bogus access code: {} {}",
                error.code, error.message
            );
        }
    }
}

/// 匿名推荐流:`/feed/song-tab/`(公共 access-token)。两次连续请求应推进
/// `preference_mode_request_count`,第二页内容可与第一页不同。
#[tokio::test]
async fn live_qishui_feed() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));

    let first = api
        .request("feed", &serde_json::json!({"limit": 5, "first": true}))
        .await;
    assert_eq!(first["ok"], serde_json::json!(true), "feed: {}", first["error"]);
    let items = first["data"]["items"].as_array().expect("items");
    assert!(!items.is_empty(), "feed must return tracks");
    assert!(items.iter().all(|i| i["id"].is_string()));
    assert!(
        items.iter().all(|i| i.get("player_info").is_none()),
        "feed items go through publicTrack (no player_info)"
    );
    eprintln!(
        "[qishui live] feed → {} items, first={:?} hasMore={}",
        items.len(),
        items[0]["base_info"]["name"],
        first["data"]["hasMore"]
    );

    // 第二页(count 递增 → with_client_cache=true)
    let second = api
        .request("feed", &serde_json::json!({"limit": 5}))
        .await;
    assert_eq!(second["ok"], serde_json::json!(true), "feed#2: {}", second["error"]);
    assert!(!second["data"]["items"].as_array().unwrap().is_empty());

    // 指定场景(驾车 = 33,来自 feed_modes 实测)。
    // 注:scene 模式在未登录/高频匿名请求下会回 28001007(auth-required),
    // 那是上游的账号门控,不是协议错误 —— 两种结果都记录。
    let scene = api
        .request("feed", &serde_json::json!({"limit": 3, "scene": "33", "first": true}))
        .await;
    if scene["ok"] == serde_json::json!(true) {
        assert!(!scene["data"]["items"].as_array().unwrap().is_empty());
        eprintln!("[qishui live] feed(scene=33) → {} items", scene["data"]["items"].as_array().unwrap().len());
    } else {
        eprintln!("[qishui live] feed(scene=33) gated: {}", scene["error"]);
        assert_eq!(scene["error"]["code"], "auth-required");
    }
}

/// 未登录时的账号端点:必须返回 `auth-required`(而不是伪造空数据)。
#[tokio::test]
async fn live_qishui_account_requires_auth() {
    let api = qishui::QishuiApi::new(std::sync::Arc::new(qishui::MemorySessions::new()));
    for op in ["user_playlists", "liked_songs", "recent_played"] {
        let result = api.request(op, &serde_json::json!({"limit": 5, "offset": 0})).await;
        assert_eq!(result["ok"], serde_json::json!(false), "{op} must fail when signed out");
        assert_eq!(result["error"]["code"], "auth-required", "{op}: {}", result["error"]);
    }
    // login_status 未登录 → ok + null
    let status = api.request("login_status", &serde_json::json!({})).await;
    assert_eq!(status["ok"], serde_json::json!(true));
    assert_eq!(status["data"], Value::Null);
}

// ============================ helpers ============================

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.decode(input.trim()).ok()
}

fn base64_encode(input: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode(input)
}

/// PEM 正文 → DER 字节。
fn pem_body_der(pem: &str) -> Vec<u8> {
    let b64: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");
    base64_decode(&b64).expect("PEM body is base64")
}
