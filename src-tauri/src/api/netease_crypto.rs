//! 网易云音乐 API 加密(逐字节移植自 Electron 端 `src/main/api/neteaseCrypto.ts`,
//! 原文件移植自安卓端 NeteaseCrypto.kt)。
//!
//! - weapi: AES-128-CBC 双层加密 + RSA(no padding)encSecKey
//! - eapi:  AES-128-ECB(PKCS7,Node `aes-128-ecb` 默认填充),摘要 md5 加盐
//! - linuxapi: AES-128-ECB 固定 Linux key
//!
//! 所有常量与算法路径与 TS 文件完全一致;对拍(交叉验证)向量见
//! `src-tauri/tests/netease_duipai.rs`。
//!
//! 说明:加密函数接收**已序列化**的 JSON 字符串而不是 `serde_json::Value`,
//! 以保证键序与 TS 端 `JSON.stringify`(插入序)一致,可做字节级对拍。

use aes::Aes128;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyInit, KeyIvInit};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use rand::Rng;

const BASE62: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const PRESET_KEY: &str = "0CoJUm6Qyw8W8jud";
const IV: &str = "0102030405060708";
const LINUX_KEY: &str = "rFgB&h#%2?^eDg:Q";
const EAPI_KEY: &str = "e82ckenh8dichen8";
const EAPI_FORMAT: &str = "%s-36cd479b6b5-%s-36cd479b6b5-%s";
const EAPI_SALT: &str = "nobody%suse%smd5forencrypt";

// 网易云公开 RSA 公钥(1024-bit,与安卓端/TS PUBLIC_KEY PEM 一致):
// 模数 n 与指数 e 自 TS 文件中的 PEM 导出(Node JWK export → hex)。
const RSA_MODULUS_HEX: &str = "e0b509f6259df8642dbc35662901477df22677ec152b5ff68ace615bb7b725152b3ab17a876aea8a5aa76d2e417629ec4ee341f56135fccf695280104e0312ecbda92557c93870114af6c9d05c4f7f0c3685b7a46bee255932575cce10b424d813cfe4875d3e82047b97ddef52741d546b8e289dc6935b3ece0462db0a22b8e7";
const RSA_EXPONENT_HEX: &str = "010001";
const RSA_LEN: usize = 128; // 1024-bit 模长 = 128 字节

type CbcAes128 = cbc::Encryptor<Aes128>;
type EcbAes128 = ecb::Encryptor<Aes128>;

/// TS `randomSecretKey()`:16 个 BASE62 随机字符。
pub fn random_secret_key() -> String {
    let mut rng = rand::thread_rng();
    (0..16)
        .map(|_| BASE62[rng.gen_range(0..BASE62.len())] as char)
        .collect()
}

/// TS `md5Hex(data)`:UTF-8 字节的 MD5 hex。
pub fn md5_hex(data: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(data.as_bytes());
    hex::encode(hasher.finalize())
}

/// TS `aesCbcEncryptBase64`:AES-128-CBC(PKCS7)→ base64。
fn aes_cbc_encrypt_base64(text: &str, key: &str) -> String {
    let ct = CbcAes128::new(key.as_bytes().into(), IV.as_bytes().into())
        .encrypt_padded_vec_mut::<Pkcs7>(text.as_bytes());
    STANDARD.encode(ct)
}

/// TS `aesEcbEncryptHex`:AES-128-ECB(PKCS7)→ 小写 hex。
/// (Node createCipheriv 默认开启 PKCS7 填充,这里显式用 Pkcs7 保持一致。)
fn aes_ecb_encrypt_hex(text: &str, key: &str) -> String {
    let ct = EcbAes128::new(key.as_bytes().into()).encrypt_padded_vec_mut::<Pkcs7>(text.as_bytes());
    hex::encode(ct)
}

/// TS `rsaNoPaddingHex`:BigInteger modPow(等价 RSA no-padding),输出定长 128 字节 hex。
fn rsa_no_padding_hex(data: &[u8]) -> String {
    assert!(
        data.len() <= RSA_LEN,
        "rsaNoPadding input must fit {} bytes",
        RSA_LEN
    );
    // no-padding 需要左填充到模长
    let mut padded = vec![0u8; RSA_LEN - data.len()];
    padded.extend_from_slice(data);
    let m = BigUint::from_bytes_be(&padded);
    let e = BigUint::from_bytes_be(&hex::decode(RSA_EXPONENT_HEX).expect("static hex"));
    let n = BigUint::from_bytes_be(&hex::decode(RSA_MODULUS_HEX).expect("static hex"));
    let c = m.modpow(&e, &n);
    let mut out = c.to_bytes_be();
    // 结果同样左填充到模长
    let mut res = vec![0u8; RSA_LEN - out.len()];
    res.append(&mut out);
    hex::encode(res)
}

/// TS `weApiEncrypt(payload)`(载荷已序列化为 `text`)→ `(params, encSecKey)`。
///
/// `random_key`:注入固定 16 字节随机键用于对拍测试;`None` 时随机生成
/// (等价 TS `randomSecretKey()`)。
pub fn weapi(text: &str, random_key: Option<&[u8]>) -> (String, String) {
    let secret_key = match random_key {
        Some(k) => {
            assert_eq!(k.len(), 16, "random_key must be 16 bytes");
            String::from_utf8(k.to_vec()).expect("random_key must be ASCII")
        }
        None => random_secret_key(),
    };
    let enc1 = aes_cbc_encrypt_base64(text, PRESET_KEY);
    let params = aes_cbc_encrypt_base64(&enc1, &secret_key);
    let reversed: String = secret_key.chars().rev().collect();
    let enc_sec_key = rsa_no_padding_hex(reversed.as_bytes());
    (params, enc_sec_key)
}

/// TS `eApiEncrypt(url, payload)`(载荷已序列化为 `data_json`)→ `params`(大写 hex)。
///
/// `url` 传请求的 pathname(TS 传 `/eapi/...`,内部替换为 `/api/...`)。
/// 注意 TS 用 `String.replace` 的"只替换第一个 %s"语义,这里用 `replacen(.., 1)` 对齐。
pub fn eapi(url: &str, data_json: &str) -> String {
    let api_path = url.replacen("/eapi", "/api", 1);
    let salted = EAPI_SALT
        .replacen("%s", &api_path, 1)
        .replacen("%s", data_json, 1);
    let message = EAPI_FORMAT
        .replacen("%s", &api_path, 1)
        .replacen("%s", data_json, 1)
        .replacen("%s", &md5_hex(&salted), 1);
    aes_ecb_encrypt_hex(&message, EAPI_KEY).to_uppercase()
}

/// TS `linuxApiEncrypt(payload)` → `eparams`(小写 hex)。
pub fn linuxapi(data_json: &str) -> String {
    aes_ecb_encrypt_hex(data_json, LINUX_KEY)
}
