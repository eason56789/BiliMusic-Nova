//! QQ 音乐原生逐字歌词 QRC(P2 移植自 Electron 端 `src/main/api/qqLyrics.ts`)。
//!
//! 协议(听屿 bundle 还原并实测,TS 头注释 1-15):
//! 1) mid → 数字歌曲 id:c.y.qq.com v8/fcg-bin/fcg_play_single_song.fcg?songmid=xxx
//! 2) 取歌词:POST u.y.qq.com/cgi-bin/musicu.fcg
//!    module = music.musichallSong.PlayLyricInfo, method = GetPlayLyricInfo
//!    param.qrc=1 / crypt=1 / ct=19 / cv=2111 / songID=数字id(附 base64 歌名/歌手/专辑)
//!    返回 req.data.lyric 为 hex 密文(trans/roma 同为 hex,可空)
//! 3) 解密:hex → 3DES-ECB(key = 24 字节固定盐 `!@#)(*$%123ZXC!@!@#)(NHL`,
//!    D-E-D 轮序)→ zlib(raw deflate)解压 → QRC 文本(XML,LyricContent 属性为正文)
//!    ⚠ QQ 的 DES 位序特殊(与 OpenSSL/node:crypto 的 des-ede3 不同,实测密文不匹配),
//!    故 [`qrc_decrypt`] 是「听屿」bundle 位级实现的原样逐行移植,勿改位序、
//!    勿替换为 `des` crate(对拍向量与字节级断言见 `src-tauri/tests/lyrics_duipai.rs`,
//!    采集脚本 `.w/qrc_duipai.cjs`)。
//! 4) 格式:[行起点ms,行时长ms] 逐字标(起点ms,时长ms[,0])既可能跟在字后(QQ 常见),
//!    也可能放在字前;解析为与网易 YRC 同构的 LyricLine(words/wordTimes)。
//!
//! 未移植:findQqRichLyrics 跨平台搜索匹配(TS 348-416,属 ipc.ts 编排范围,跳过)。
//!
//! **inflate 依赖现状(阻塞项)**:Cargo.toml 冻结、无 flate2/miniz_oxide,
//! [`qrc_inflate`] 为文档化占位实现,恒返回 None;解密链路在
//! [`decrypt_qrc_payload`] 处把输入/输出边界切干净(qrc_decrypt → Vec<u8>),
//! 集成方加入 flate2 后只需在 [`qrc_inflate`] 内接线(见其 doc 注释)。

use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult};

const UA: &str = "okhttp/3.14.9";

// ============ QQ 私有 DES(自「听屿」bundle 原样移植,勿改位序) ============

/// S 盒(8×64,TS 26-35 逐项一致)
const SBOX: [[u8; 64]; 8] = [
    [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 15, 12, 0, 1, 10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 10, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
];

/// TS bitAt(38-42):从 64 位块(8 字节数组)按 QQ 位序取第 t 位放到输出第 n 位。
fn bit_at(block: &[u8], t: usize, n: u32) -> u32 {
    let byte = (t / 32) * 4 + 3 - (t % 32) / 8;
    let bit = 7 - (t % 8);
    (((block[byte] >> bit) & 1) as u32) << n
}

/// TS bitFromWord(45-47):从 32 位整数取第 t 位(高位起)放到输出第 n 位。
fn bit_from_word(e: u32, t: u32, n: u32) -> u32 {
    ((e >> (31 - t)) & 1) << n
}

/// TS shl32(50-52):(e<<t) 截断到 32 位后取 2147483648 位再逻辑右移 n。
/// JS `<<`/`>>>` 均为 32 位环绕运算,与 u32 的移位逐位一致。
fn shl32(e: u32, t: u32, n: u32) -> u32 {
    ((e << t) & 0x8000_0000) >> n
}

/// TS sboxIdx(55-57):S 盒行/列换算(QQ 位序)。返回值 ≤ 63,转 usize 供数组索引。
fn sbox_idx(e: u32) -> usize {
    ((e & 32) | ((e & 31) >> 1) | ((e & 1) << 4)) as usize
}

/// TS ipSplit(60-65):初始置换 IP,8 字节块 → [L0, R0](位序逐项照抄)。
fn ip_split(e: &[u8]) -> (u32, u32) {
    let l = bit_at(e, 57, 31)
        | bit_at(e, 49, 30)
        | bit_at(e, 41, 29)
        | bit_at(e, 33, 28)
        | bit_at(e, 25, 27)
        | bit_at(e, 17, 26)
        | bit_at(e, 9, 25)
        | bit_at(e, 1, 24)
        | bit_at(e, 59, 23)
        | bit_at(e, 51, 22)
        | bit_at(e, 43, 21)
        | bit_at(e, 35, 20)
        | bit_at(e, 27, 19)
        | bit_at(e, 19, 18)
        | bit_at(e, 11, 17)
        | bit_at(e, 3, 16)
        | bit_at(e, 61, 15)
        | bit_at(e, 53, 14)
        | bit_at(e, 45, 13)
        | bit_at(e, 37, 12)
        | bit_at(e, 29, 11)
        | bit_at(e, 21, 10)
        | bit_at(e, 13, 9)
        | bit_at(e, 5, 8)
        | bit_at(e, 63, 7)
        | bit_at(e, 55, 6)
        | bit_at(e, 47, 5)
        | bit_at(e, 39, 4)
        | bit_at(e, 31, 3)
        | bit_at(e, 23, 2)
        | bit_at(e, 15, 1)
        | bit_at(e, 7, 0);
    let r = bit_at(e, 56, 31)
        | bit_at(e, 48, 30)
        | bit_at(e, 40, 29)
        | bit_at(e, 32, 28)
        | bit_at(e, 24, 27)
        | bit_at(e, 16, 26)
        | bit_at(e, 8, 25)
        | bit_at(e, 0, 24)
        | bit_at(e, 58, 23)
        | bit_at(e, 50, 22)
        | bit_at(e, 42, 21)
        | bit_at(e, 34, 20)
        | bit_at(e, 26, 19)
        | bit_at(e, 18, 18)
        | bit_at(e, 10, 17)
        | bit_at(e, 2, 16)
        | bit_at(e, 60, 15)
        | bit_at(e, 52, 14)
        | bit_at(e, 44, 13)
        | bit_at(e, 36, 12)
        | bit_at(e, 28, 11)
        | bit_at(e, 20, 10)
        | bit_at(e, 12, 9)
        | bit_at(e, 4, 8)
        | bit_at(e, 62, 7)
        | bit_at(e, 54, 6)
        | bit_at(e, 46, 5)
        | bit_at(e, 38, 4)
        | bit_at(e, 30, 3)
        | bit_at(e, 22, 2)
        | bit_at(e, 14, 1)
        | bit_at(e, 6, 0);
    (l, r)
}

/// TS ipInverse(68-79):逆初始置换,32 位 R/L → 8 字节(字节序 3,2,1,0,7,6,5,4 原样)。
fn ip_inverse(l: u32, r: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[3] = (bit_from_word(r, 7, 7) | bit_from_word(l, 7, 6) | bit_from_word(r, 15, 5) | bit_from_word(l, 15, 4) | bit_from_word(r, 23, 3) | bit_from_word(l, 23, 2) | bit_from_word(r, 31, 1) | bit_from_word(l, 31, 0)) as u8;
    out[2] = (bit_from_word(r, 6, 7) | bit_from_word(l, 6, 6) | bit_from_word(r, 14, 5) | bit_from_word(l, 14, 4) | bit_from_word(r, 22, 3) | bit_from_word(l, 22, 2) | bit_from_word(r, 30, 1) | bit_from_word(l, 30, 0)) as u8;
    out[1] = (bit_from_word(r, 5, 7) | bit_from_word(l, 5, 6) | bit_from_word(r, 13, 5) | bit_from_word(l, 13, 4) | bit_from_word(r, 21, 3) | bit_from_word(l, 21, 2) | bit_from_word(r, 29, 1) | bit_from_word(l, 29, 0)) as u8;
    out[0] = (bit_from_word(r, 4, 7) | bit_from_word(l, 4, 6) | bit_from_word(r, 12, 5) | bit_from_word(l, 12, 4) | bit_from_word(r, 20, 3) | bit_from_word(l, 20, 2) | bit_from_word(r, 28, 1) | bit_from_word(l, 28, 0)) as u8;
    out[7] = (bit_from_word(r, 3, 7) | bit_from_word(l, 3, 6) | bit_from_word(r, 11, 5) | bit_from_word(l, 11, 4) | bit_from_word(r, 19, 3) | bit_from_word(l, 19, 2) | bit_from_word(r, 27, 1) | bit_from_word(l, 27, 0)) as u8;
    out[6] = (bit_from_word(r, 2, 7) | bit_from_word(l, 2, 6) | bit_from_word(r, 10, 5) | bit_from_word(l, 10, 4) | bit_from_word(r, 18, 3) | bit_from_word(l, 18, 2) | bit_from_word(r, 26, 1) | bit_from_word(l, 26, 0)) as u8;
    out[5] = (bit_from_word(r, 1, 7) | bit_from_word(l, 1, 6) | bit_from_word(r, 9, 5) | bit_from_word(l, 9, 4) | bit_from_word(r, 17, 3) | bit_from_word(l, 17, 2) | bit_from_word(r, 25, 1) | bit_from_word(l, 25, 0)) as u8;
    out[4] = (bit_from_word(r, 0, 7) | bit_from_word(l, 0, 6) | bit_from_word(r, 8, 5) | bit_from_word(l, 8, 4) | bit_from_word(r, 16, 3) | bit_from_word(l, 16, 2) | bit_from_word(r, 24, 1) | bit_from_word(l, 24, 0)) as u8;
    out
}

/// TS feistel(82-88):轮函数 f(R, 子密钥)。展开/E 盒/S 盒/P 盒位序逐项照抄。
fn feistel(e: u32, t: &[u32; 6]) -> u32 {
    let exp_l = (shl32(e, 31, 0)
        | ((e & 4026531840) >> 1)
        | shl32(e, 4, 5)
        | shl32(e, 3, 6)
        | ((e & 251658240) >> 3)
        | shl32(e, 8, 11)
        | shl32(e, 7, 12)
        | ((e & 15728640) >> 5)
        | shl32(e, 12, 17)
        | shl32(e, 11, 18)
        | ((e & 983040) >> 7)
        | shl32(e, 16, 23)) as u32;
    let exp_r = (shl32(e, 15, 0)
        | ((e & 61440) << 15)
        | shl32(e, 20, 5)
        | shl32(e, 19, 6)
        | ((e & 3840) << 13)
        | shl32(e, 24, 11)
        | shl32(e, 23, 12)
        | ((e & 240) << 11)
        | shl32(e, 28, 17)
        | shl32(e, 27, 18)
        | ((e & 15) << 9)
        | shl32(e, 0, 23)) as u32;
    let x = [
        (((exp_l >> 24) & 255) ^ t[0]) as u8,
        (((exp_l >> 16) & 255) ^ t[1]) as u8,
        (((exp_l >> 8) & 255) ^ t[2]) as u8,
        (((exp_r >> 24) & 255) ^ t[3]) as u8,
        (((exp_r >> 16) & 255) ^ t[4]) as u8,
        (((exp_r >> 8) & 255) ^ t[5]) as u8,
    ];
    let s = ((SBOX[0][sbox_idx((x[0] >> 2) as u32)] as u32) << 28
        | (SBOX[1][sbox_idx((((x[0] & 3) << 4) | (x[1] >> 4)) as u32)] as u32) << 24
        | (SBOX[2][sbox_idx((((x[1] & 15) << 2) | (x[2] >> 6)) as u32)] as u32) << 20
        | (SBOX[3][sbox_idx((x[2] & 63) as u32)] as u32) << 16
        | (SBOX[4][sbox_idx((x[3] >> 2) as u32)] as u32) << 12
        | (SBOX[5][sbox_idx((((x[3] & 3) << 4) | (x[4] >> 4)) as u32)] as u32) << 8
        | (SBOX[6][sbox_idx((((x[4] & 15) << 2) | (x[5] >> 6)) as u32)] as u32) << 4
        | (SBOX[7][sbox_idx((x[5] & 63) as u32)] as u32)) as u32;
    shl32(s, 15, 0)
        | shl32(s, 6, 1)
        | shl32(s, 19, 2)
        | shl32(s, 20, 3)
        | shl32(s, 28, 4)
        | shl32(s, 11, 5)
        | shl32(s, 27, 6)
        | shl32(s, 16, 7)
        | shl32(s, 0, 8)
        | shl32(s, 14, 9)
        | shl32(s, 22, 10)
        | shl32(s, 25, 11)
        | shl32(s, 4, 12)
        | shl32(s, 17, 13)
        | shl32(s, 30, 14)
        | shl32(s, 9, 15)
        | shl32(s, 1, 16)
        | shl32(s, 7, 17)
        | shl32(s, 23, 18)
        | shl32(s, 13, 19)
        | shl32(s, 31, 20)
        | shl32(s, 26, 21)
        | shl32(s, 2, 22)
        | shl32(s, 8, 23)
        | shl32(s, 18, 24)
        | shl32(s, 12, 25)
        | shl32(s, 29, 26)
        | shl32(s, 5, 27)
        | shl32(s, 21, 28)
        | shl32(s, 10, 29)
        | shl32(s, 3, 30)
        | shl32(s, 24, 31)
}

/// TS desBlock(91-100):单块 DES(dir 经由子密钥轮序表达,这里只消费现成子密钥)。
fn des_block(e: &[u8], t: &[[u32; 6]; 16]) -> [u8; 8] {
    let (mut l, mut r) = ip_split(e);
    for i in 0..15 {
        let prev = r;
        r = feistel(r, &t[i]) ^ l;
        l = prev;
    }
    l = feistel(r, &t[15]) ^ l;
    ip_inverse(l, r)
}

/// TS keySchedule(103-124):8 字节密钥 → 16 轮子密钥(dir=0 时轮序反转)。
fn key_schedule(e: &[u8], dir: u8) -> [[u32; 6]; 16] {
    let mut subkeys = [[0u32; 6]; 16];
    let shifts = [1usize, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
    let pc1_l = [56usize, 48, 40, 32, 24, 16, 8, 0, 57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35];
    let pc1_r = [62usize, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 60, 52, 44, 36, 28, 20, 12, 4, 27, 19, 11, 3];
    let pc2 = [13u32, 16, 10, 23, 0, 4, 2, 27, 14, 5, 20, 9, 22, 18, 11, 3, 25, 7, 15, 6, 26, 19, 12, 1, 40, 51, 30, 36, 46, 54, 29, 39, 50, 44, 32, 47, 43, 48, 38, 55, 33, 52, 45, 41, 49, 35, 28, 31];
    let mut c: u32 = 0;
    for (i, &p) in pc1_l.iter().enumerate() {
        c |= bit_at(e, p, 31 - i as u32);
    }
    let mut d: u32 = 0;
    for (i, &p) in pc1_r.iter().enumerate() {
        d |= bit_at(e, p, 31 - i as u32);
    }
    for round in 0..16usize {
        let s = shifts[round] as u32;
        // TS:(((c << s) | (c >>> (28 - s))) & 4294967280) >>> 0
        c = ((c << s) | (c >> (28 - s))) & 0xFFFF_FFF0;
        d = ((d << s) | (d >> (28 - s))) & 0xFFFF_FFF0;
        let idx = if dir == 0 { 15 - round } else { round };
        let sk = &mut subkeys[idx];
        for i in 0..24usize {
            sk[i / 8] |= bit_from_word(c, pc2[i], 7 - (i % 8) as u32);
        }
        for i in 24..48usize {
            sk[i / 8] |= bit_from_word(d, pc2[i] - 27, 7 - (i % 8) as u32);
        }
    }
    subkeys
}

/// TS tripleKeys(127-134):24 字节盐拆三段 8 字节密钥。
/// dir=1 加密轮序 [K1e,K2d,K3e];dir=0 解密轮序 [K3d,K2e,K1d]。
fn triple_keys(e: &[u8], dir: u8) -> [[[u32; 6]; 16]; 3] {
    let k1 = &e[0..8];
    let k2 = &e[8..16];
    let k3 = &e[16..24];
    if dir == 1 {
        [key_schedule(k1, 1), key_schedule(k2, 0), key_schedule(k3, 1)]
    } else {
        [key_schedule(k3, 0), key_schedule(k2, 1), key_schedule(k1, 0)]
    }
}

/// TS desTriple(137-141):三段密钥依次各处理一块。
fn des_triple(e: &[u8], keys: &[[[u32; 6]; 16]; 3]) -> [u8; 8] {
    let mut block = des_block(e, &keys[0]);
    block = des_block(&block, &keys[1]);
    des_block(&block, &keys[2])
}

/// QRC 固定解密盐(24 字节,TS 144)
const QRC_KEY_SALT: &[u8; 24] = b"!@#)(*$%123ZXC!@!@#)(NHL";

/// TS 150-151 的 `trimmed.match(/.{1,2}/g).map(parseInt(h,16))` 手工等价:
/// 两两成组;奇数长度时末位单字符按 `parseInt('N',16)` 得 `0x0N`。
/// (TS 对非法 hex 字符得 NaN→0;Rust 侧改为显式报错,调用方按无歌词回退,更安全。)
fn parse_qrc_hex(trimmed: &str) -> Result<Vec<u8>, String> {
    fn nib(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    let b = trimmed.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2 + 1);
    let mut i = 0usize;
    while i < b.len() {
        let hi = nib(b[i]).ok_or_else(|| format!("invalid hex char at byte {i}"))?;
        if i + 1 < b.len() {
            let lo = nib(b[i + 1]).ok_or_else(|| format!("invalid hex char at byte {}", i + 1))?;
            out.push((hi << 4) | lo);
            i += 2;
        } else {
            out.push(hi);
            i += 1;
        }
    }
    Ok(out)
}

/// QRC 解密阶段:hex 密文 → 3DES-ECB(D-E-D)→ 原始字节(TS 147-163)。
/// 非整块尾部按 TS 语义零填充成整块解密、再截回原长度。
/// 输出即 zlib 压缩流(实测以 `78 9c` 开头),交 [`qrc_inflate`] 解压。
pub fn qrc_decrypt(hex_str: &str) -> Result<Vec<u8>, String> {
    let trimmed = hex_str.trim();
    if trimmed.is_empty() {
        return Err("QRC 密文为空".to_string());
    }
    let data = parse_qrc_hex(trimmed)?;
    if data.is_empty() {
        return Err("QRC 密文为空".to_string());
    }
    let keys = triple_keys(QRC_KEY_SALT, 0);
    let mut out = vec![0u8; data.len()];
    let mut off = 0usize;
    while off < data.len() {
        let end = std::cmp::min(off + 8, data.len());
        let seg = &data[off..end];
        let mut block = [0u8; 8];
        block[..seg.len()].copy_from_slice(seg);
        let dec = des_triple(&block, &keys);
        out[off..end].copy_from_slice(&dec[..seg.len()]);
        off += 8;
    }
    Ok(out)
}

/// QRC zlib(raw deflate)解压阶段 —— **占位实现,恒返回 None**。
///
/// Cargo.toml 冻结、无 flate2/miniz_oxide 可用;按任务约定不在本文件手搓 inflate,
/// 边界保持干净:[`qrc_decrypt`] 输出 `Vec<u8>`(zlib 流),本函数负责其后的
/// `String` 解压输出。集成方加入 flate2 后接线示例(flate2::read::ZlibDecoder
/// 对应 TS `inflateSync`,带 zlib 头;TS 失败再回退 `inflateRawSync`):
///
/// ```ignore
/// use std::io::Read;
/// pub fn qrc_inflate(data: &[u8]) -> Option<String> {
///     let zlib = || -> Option<Vec<u8>> {
///         let mut d = flate2::read::ZlibDecoder::new(data);
///         let mut out = Vec::new();
///         d.read_to_end(&mut out).ok()?;
///         Some(out)
///     };
///     let raw = || -> Option<Vec<u8>> {
///         let mut d = flate2::read::DeflateDecoder::new(data);
///         let mut out = Vec::new();
///         d.read_to_end(&mut out).ok()?;
///         Some(out)
///     };
///     let bytes = zlib().or_else(raw)?;
///     String::from_utf8(bytes).ok()
/// }
/// ```
/// QRC zlib(raw deflate)解压:zlib 失败回退 raw deflate
/// (对应 TS inflateSync → inflateRawSync 回退)。
pub fn qrc_inflate(data: &[u8]) -> Option<String> {
    use std::io::Read;
    let zlib = || -> Option<Vec<u8>> {
        let mut d = flate2::read::ZlibDecoder::new(data);
        let mut out = Vec::new();
        d.read_to_end(&mut out).ok()?;
        Some(out)
    };
    let raw = || -> Option<Vec<u8>> {
        let mut d = flate2::read::DeflateDecoder::new(data);
        let mut out = Vec::new();
        d.read_to_end(&mut out).ok()?;
        Some(out)
    };
    let bytes = zlib().or_else(raw)?;
    String::from_utf8(bytes).ok()
}

/// TS decryptQrcPayload(147-170):hex → 3DES 解密 → zlib 解压 → UTF-8 明文。
/// (TS inflateSync 失败回退 inflateRawSync;占位阶段统一在此报「解压不可用」。)
pub fn decrypt_qrc_payload(hex_str: &str) -> Result<String, String> {
    let data = qrc_decrypt(hex_str)?;
    qrc_inflate(&data)
        .ok_or_else(|| "qrc_inflate unavailable: flate2 not in frozen Cargo.toml (inflate boundary documented in qq_lyrics.rs)".to_string())
}

// ============ QRC 文本解析(TS 172-241) ============

/// TS extractLyricContent(175-178):抽 LyricContent="..." 属性正文(失败原样返回)。
/// 等价正则 `/LyricContent="([\s\S]*)"\s*\/?>/` 的贪婪语义:捕获终点是最后一个
/// 「其后为 `\s*/?>`」的引号;找不到起点或无合法终点时原样返回。
pub fn extract_lyric_content(text: &str) -> String {
    const NEEDLE: &str = "LyricContent=\"";
    if let Some(pos) = text.find(NEEDLE) {
        let start = pos + NEEDLE.len();
        let b = text.as_bytes();
        let mut best: Option<usize> = None;
        for (i, &c) in b.iter().enumerate().skip(start) {
            if c != b'"' {
                continue;
            }
            let mut j = i + 1;
            while let Some(&w) = b.get(j) {
                if matches!(w, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C) {
                    j += 1;
                } else {
                    break;
                }
            }
            if b.get(j) == Some(&b'/') {
                j += 1;
            }
            if b.get(j) == Some(&b'>') {
                best = Some(i); // 贪婪:持续覆盖 → 取最后一个合法引号
            }
        }
        if let Some(end) = best {
            return text[start..end].to_string();
        }
    }
    text.to_string()
}

/// QRC 逐字标(TS tags 数组元素)
struct QrcTag {
    start_ms: i64,
    #[allow(dead_code)]
    dur_ms: i64,
    seg_start: usize,
    seg_end: usize,
}

/// 从 `b[*cursor..]` 扫描下一个逐字标 `\((\d+),(\d+)(?:,\d+)?\)`。
/// 匹配成功返回标签并把 `*cursor` 推进到 `)` 之后;失败推进 1 字节
/// (正则在失败位置前进 1 的语义;`\d+` 极大匹配后无回腾空间,贪婪扫描即等价)。
fn next_qrc_tag(b: &[u8], cursor: &mut usize) -> Option<QrcTag> {
    while *cursor < b.len() {
        if b[*cursor] != b'(' {
            *cursor += 1;
            continue;
        }
        let start_pos = *cursor;
        let mut j = start_pos + 1;
        let (start_ms, _) = match take_digits_qrc(b, &mut j) {
            Some(v) => v,
            None => {
                *cursor += 1;
                continue;
            }
        };
        if b.get(j) != Some(&b',') {
            *cursor += 1;
            continue;
        }
        j += 1;
        let (dur_ms, _) = match take_digits_qrc(b, &mut j) {
            Some(v) => v,
            None => {
                *cursor += 1;
                continue;
            }
        };
        // 可选第三段 `,digits`:尝试匹配,失败回退(等价 `(?:,\d+)?`)
        if b.get(j) == Some(&b',') {
            let save = j;
            j += 1;
            match take_digits_qrc(b, &mut j) {
                Some(_) => {}
                None => j = save,
            }
        }
        if b.get(j) != Some(&b')') {
            *cursor += 1;
            continue;
        }
        j += 1;
        *cursor = j;
        return Some(QrcTag {
            start_ms,
            dur_ms,
            seg_start: start_pos,
            seg_end: j,
        });
    }
    None
}

/// 与 lyrics.rs 的 take_digits 相同语义(本文件保持自包含,不跨模块依赖)。
fn take_digits_qrc(b: &[u8], i: &mut usize) -> Option<(i64, usize)> {
    let mut val: i64 = 0;
    let mut n = 0usize;
    while let Some(&c) = b.get(*i) {
        if !c.is_ascii_digit() {
            break;
        }
        val = val.saturating_mul(10).saturating_add((c - b'0') as i64);
        *i += 1;
        n += 1;
    }
    if n == 0 {
        None
    } else {
        Some((val, n))
    }
}

/// QRC 行头 `[start,dur]` 匹配(TS `raw.match(/^\[(\d+),(\d+)\](.*)/)`,
/// 注意作用在**未 trim** 的原始行上),返回 `(结束位置, start_ms)`。
fn try_qrc_head(b: &[u8]) -> Option<(usize, i64)> {
    if b.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    let (start_ms, _) = take_digits_qrc(b, &mut i)?;
    if b.get(i) != Some(&b',') {
        return None;
    }
    i += 1;
    if take_digits_qrc(b, &mut i).is_none() {
        return None;
    }
    if b.get(i) != Some(&b']') {
        return None;
    }
    Some((i + 1, start_ms))
}

/// 按 JS `str.split(/\r?\n/)` 切行(与 lyrics.rs 同实现,保持文件自包含)。
fn split_lines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    loop {
        match rest.find('\n') {
            Some(i) => {
                let mut line = &rest[..i];
                if line.ends_with('\r') {
                    line = &line[..line.len() - 1];
                }
                out.push(line);
                rest = &rest[i + 1..];
            }
            None => {
                out.push(rest);
                break;
            }
        }
    }
    out
}

/// TS parseQrc(186-241):解析 QRC 逐字行 → 与 parseYrc 同构的 LyricLine 数组。
///
/// 行头 `[行起点ms,行时长ms]`;逐字标与字文本按标点切段,再按「标在字后/字前」
/// 两种布局配对(wordTimes/words 语义与网易 YRC 完全一致)。
pub fn parse_qrc(content: &str) -> Vec<Value> {
    let mut lines: Vec<Value> = Vec::new();
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    for raw in split_lines(content) {
        let b = raw.as_bytes();
        let (head_end, start_ms) = match try_qrc_head(b) {
            Some(v) => v,
            None => continue,
        };
        let body = &raw[head_end..];

        // 逐字标扫描(TS 196-205)
        let mut tags: Vec<QrcTag> = Vec::new();
        let mut cursor = 0usize;
        while let Some(t) = next_qrc_tag(body.as_bytes(), &mut cursor) {
            tags.push(t);
        }
        if tags.is_empty() {
            continue;
        }

        // 切段:标点之间的文本段(TS 207-213)
        let mut segs: Vec<&str> = Vec::with_capacity(tags.len() + 1);
        let mut seg_cursor = 0usize;
        for t in &tags {
            segs.push(&body[seg_cursor..t.seg_start]);
            seg_cursor = t.seg_end;
        }
        segs.push(&body[seg_cursor..]);

        // 布局判断(TS 216-217):首段非空且末段为空 → 标在字后;反之标在字前
        let first_nonempty = !segs[0].trim().is_empty();
        let last_empty = segs[segs.len() - 1].trim().is_empty();
        let tag_after_word = first_nonempty && last_empty;
        let tag_before_word = !first_nonempty && !last_empty;

        // 逐词配对(TS 219-230)
        let mut words: Vec<(String, i64)> = Vec::new();
        for (i, t) in tags.iter().enumerate() {
            let before = segs.get(i).copied().unwrap_or("");
            let after = segs.get(i + 1).copied().unwrap_or("");
            let text = if tag_after_word {
                before
            } else if tag_before_word || (!after.trim().is_empty() && before.trim().is_empty()) {
                after
            } else if !before.trim().is_empty() && after.trim().is_empty() {
                before
            } else if after.chars().count() >= before.chars().count() {
                after
            } else {
                before
            };
            if text.is_empty() {
                continue;
            }
            words.push((text.to_string(), t.start_ms));
        }
        let joined: String = words.iter().map(|(t, _)| t.as_str()).collect();
        let text = joined.trim();
        if text.is_empty() {
            continue;
        }
        let words_json: Vec<Value> = words
            .iter()
            .map(|(t, ms)| json!({ "text": t, "timeMs": ms }))
            .collect();
        let word_times: Vec<Value> = words.iter().map(|(_, ms)| json!(ms)).collect();
        lines.push(json!({
            "timeMs": start_ms,
            "text": text,
            "wordTimes": word_times,
            "words": words_json,
        }));
    }
    super::lyrics::sort_lines(&mut lines);
    lines
}

// ============ 请求链路(TS 243-339) ============

/// QQ 歌曲元信息(mid → 数字 id / 歌名 / 时长 / 歌手 / 专辑,TS 245-274)。
struct QqTrackInfo {
    id: u64,
    name: String,
    interval: i64,
    singers: Vec<String>,
    album_name: Option<String>,
}

/// TS getTrackInfoByMid(254-274):mid → 数字 id + 元信息(数字 id 是
/// GetPlayLyricInfo 的必填参数)。无 id / 无歌名 → Ok(None)。
async fn get_track_info_by_mid(song_mid: &str) -> HttpResult<Option<QqTrackInfo>> {
    let url = format!(
        "https://c.y.qq.com/v8/fcg-bin/fcg_play_single_song.fcg?songmid={}&platform=yqq&format=json",
        http::form_urlencode(song_mid)
    );
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(UA),
    );
    headers.insert(
        reqwest::header::REFERER,
        reqwest::header::HeaderValue::from_static("https://y.qq.com/"),
    );
    let resp = http::http_get_text(&url, &headers).await?;
    let json: Value = serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}")))?;
    // TS:track = Array.isArray(json?.data) ? json.data[0] : json?.data
    let track = if json.get("data").and_then(Value::as_array).is_some() {
        json["data"][0].clone()
    } else {
        json.get("data").cloned().unwrap_or(Value::Null)
    };
    let id = track.get("id").and_then(Value::as_u64).unwrap_or(0);
    let name = track.get("name").and_then(Value::as_str).unwrap_or("");
    if id == 0 || name.is_empty() {
        return Ok(None);
    }
    // TS interval = Math.floor(Number(track?.interval ?? 0) || 0)
    let interval = track
        .get("interval")
        .and_then(Value::as_f64)
        .map(|v| v.floor() as i64)
        .unwrap_or(0);
    let singers = track
        .get("singer")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| {
                    s.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default();
    let album_name = track
        .get("album")
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    Ok(Some(QqTrackInfo {
        id,
        name: name.to_string(),
        interval,
        singers,
        album_name,
    }))
}

/// TS b64(276):`Buffer.from(s, 'utf8').toString('base64')`。
fn b64_utf8(s: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
}

/// TS fetchQrcHex(279-331):取 QRC 歌词密文(hex);无歌词/无 QRC 时 lyric 为空串。
/// 「听屿」实测可用的移动端 comm(QQ音乐极速版 App 指纹),匿名即可拿到 QRC。
/// 请求体为手工构造的 JSON 字符串,键序与 TS `JSON.stringify`(插入序)逐键一致。
async fn fetch_qrc_hex(track: &QqTrackInfo) -> HttpResult<String> {
    let album_name_b64 = b64_utf8(track.album_name.as_deref().unwrap_or(""));
    let singer_name_b64 = b64_utf8(&track.singers.join(", "));
    let song_name_b64 = b64_utf8(&track.name);
    let interval = track.interval;
    let body = format!(
        "{{\"comm\":{{\"ct\":11,\"cv\":\"1003006\",\"v\":\"1003006\",\"os_ver\":\"15\",\"phonetype\":\"24122RKC7C\",\"rom\":\"Redmi/miro/miro:15/AE3A.240806.005/OS2.0.102.0.VOMCNXM:user/release-keys\",\"tmeAppID\":\"qqmusiclight\",\"nettype\":\"NETWORK_WIFI\",\"udid\":\"0\",\"uid\":\"0\"}},\"req\":{{\"module\":\"music.musichallSong.PlayLyricInfo\",\"method\":\"GetPlayLyricInfo\",\"param\":{{\"albumName\":\"{album_name_b64}\",\"crypt\":1,\"ct\":19,\"cv\":2111,\"interval\":{interval},\"lrc_t\":0,\"qrc\":1,\"qrc_t\":0,\"roma\":1,\"roma_t\":0,\"singerName\":\"{singer_name_b64}\",\"songID\":{},\"songName\":\"{song_name_b64}\",\"trans\":1,\"trans_t\":0,\"type\":0}}}}}}",
        track.id
    );
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    // TS Cookie: 'tmeLoginType=-1;'
    headers.insert(
        reqwest::header::COOKIE,
        reqwest::header::HeaderValue::from_static("tmeLoginType=-1;"),
    );
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(UA),
    );
    let resp = http::http_post_text(
        "https://u.y.qq.com/cgi-bin/musicu.fcg",
        body.as_bytes(),
        &headers,
    )
    .await?;
    let json: Value = serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}")))?;
    let top_code = json.get("code").and_then(Value::as_i64);
    let req_code = json.pointer("/req/code").and_then(Value::as_i64);
    if top_code != Some(0) || req_code != Some(0) {
        return Err(HttpError(format!(
            "QQ音乐歌词接口错误 code={}/{}",
            top_code.map(|c| c.to_string()).unwrap_or_else(|| "?".to_string()),
            req_code.map(|c| c.to_string()).unwrap_or_else(|| "?".to_string())
        )));
    }
    Ok(json
        .pointer("/req/data/lyric")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

/// TS getQqRichLyrics(426-449)主入口(去掉可选 songId 形参;调用方已知数字 id
/// 时可在扩展时补一个透传形参)。成功返回与 parseYrc 同构的逐字行;
/// 无歌词、无 QRC、解密/解析失败均 Ok(None)(调用方回退网易云)。
///
/// 与 TS 的差异:传输层错误(HTTP 非 2xx、JSON 解析)以 `Err` 透出而非吞成 None,
/// 便于诊断;调用方 `unwrap_or(None)` 即得 TS 的 catch-all 语义。
/// 当前占位阶段:解密可达字节级一致,但 [`qrc_inflate`] 未接线,故此处恒 Ok(None)。
pub async fn get_qq_lyric(song_mid: &str) -> HttpResult<Option<Vec<Value>>> {
    let track = match get_track_info_by_mid(song_mid).await? {
        Some(t) => t,
        None => return Ok(None),
    };
    let hex = fetch_qrc_hex(&track).await?;
    if hex.is_empty() {
        return Ok(None);
    }
    let plain = match decrypt_qrc_payload(&hex) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[QqLyrics] decrypt/inflate failed: {e}");
            return Ok(None);
        }
    };
    let text = extract_lyric_content(&plain);
    let lines = parse_qrc(&text);
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(lines))
}
