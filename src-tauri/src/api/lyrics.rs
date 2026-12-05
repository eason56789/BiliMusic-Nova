//! 歌词解析(P2 移植自 Electron 端 `src/main/api/lyrics.ts` 的纯函数部分)。
//!
//! 本阶段只移植与平台无关的解析/加工逻辑(TS 行号对照):
//! - [`parse_lrc`]:TS 15-31,LRC `[mm:ss.xx]` 行解析(多时间标签、元数据标签剥离)
//! - [`parse_yrc`]:TS 45-94,网易云 YRC 逐字歌词,两种线上格式:
//!   A) 标准 `[start,dur](wStart,wDur,0)word...` 文本;
//!   B) 逐行 JSON `{"t":ms,"c":[{"tx":"..."}]}`(无逐字时间,如 Faded 36990266)
//! - [`pick_lines`]:TS 197-203,yrc 优先但行数不足 lrc 六成时回退
//! - [`merge_translation`]:TS 133-188,tlyric 按时间对齐合并(中位数偏移修正)
//! - [`has_rich_timing`]:TS 210-216,抽样判断整首是否具备逐字能力
//! - [`strip_lines`]:TS 107-118,剥离行首行尾音乐装饰符号(带逐字的行不清洗)
//! - [`get_netease_lyrics_result`]:TS getLyrics 330-342 的网易云原生分支
//!
//! 未移植(按任务范围跳过):B站 AI 字幕(bilibili 侧)、跨平台匹配(ipc.ts)、
//! lyricCache(TS 97/421-425,属编排层状态)、enrichWithRichTiming(依赖 QQ/搜索编排)。
//!
//! 输出为 `serde_json::Value`,字段形状与 `src/shared/types.ts` 的
//! `LyricLine { timeMs, text, wordTimes?, words?, trans? }` 一致。
//! 注意:serde_json(未开 preserve_order)对象键按字母序输出,消费方按键读取不受影响;
//! 接入 commands 层如需与 TS JSON.stringify 完全同序,可改用带 preserve_order 的构建。
//!
//! TS 用正则实现,本文件无 regex 依赖(Cargo.toml 冻结),全部为手工扫描;
//! 扫描语义与 JS 正则逐条对齐(见各函数内注释),对拍向量见
//! `src-tauri/tests/lyrics_duipai.rs`(向量采集脚本 `.w/lyrics_duipai.cjs`)。

use serde_json::{json, Map, Value};

use super::netease_lyric;

/// 按 JS `str.split(/\r?\n/)` 切行(保留行尾空元素,与 split 语义一致)。
pub(crate) fn split_lines(s: &str) -> Vec<&str> {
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

/// JS `Math.round`:floor(x + 0.5)(负半数方向与 Rust f64::round 不同,此实现逐位一致)。
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// 从 `b[*i..]` 取连续 ASCII 数字(≥1 位)。
/// 成功返回 `(值, 位数)` 并把 `*i` 推进到数字串之后;失败返回 None 且不推进。
/// JS `\d+` 贪婪匹配后无回腾空间(后续必需字符均非数字),故贪婪扫描即等价。
fn take_digits(b: &[u8], i: &mut usize) -> Option<(i64, usize)> {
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

/// 尝试在 `b[start..]` 匹配一个 LRC 时间标签 `\[(\d+):(\d+)(?:[.:](\d+))?\]`。
/// 返回 `(匹配结束位置, 分, 秒, Option<(小数部分, 位数)>)`。
/// 与正则语义的对齐:小数分组可选,但出现 `.`/`:` 后必须有数字,否则整个匹配在此
/// 起点失败(正则回腾也救不回来:分/秒的数字串都是极大匹配,其后必需字符不是数字)。
fn try_lrc_tag(b: &[u8], start: usize) -> Option<(usize, i64, i64, Option<(i64, usize)>)> {
    if b.get(start) != Some(&b'[') {
        return None;
    }
    let mut i = start + 1;
    let (min, _) = take_digits(b, &mut i)?;
    if b.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let (sec, _) = take_digits(b, &mut i)?;
    let mut frac = None;
    if matches!(b.get(i), Some(b'.') | Some(b':')) {
        i += 1;
        let (v, digits) = take_digits(b, &mut i)?;
        frac = Some((v, digits));
    }
    if b.get(i) != Some(&b']') {
        return None;
    }
    Some((i + 1, min, sec, frac))
}

/// JS `raw.replace(/\[[^\]]*\]/g, '')`:从左到右删除所有完整中括号组
/// (含空组 `[]` 与元数据 `[ti:xx]`;无闭合的 `[` 原样保留)。
/// 只在 ASCII `[`/`]` 处切割,字节位置必为 UTF-8 字符边界。
fn strip_bracket_groups(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    let mut last = 0usize;
    while i < b.len() {
        if b[i] == b'[' {
            if let Some(rel) = b[i + 1..].iter().position(|&c| c == b']') {
                let close = i + 1 + rel;
                out.extend_from_slice(&b[last..i]);
                i = close + 1;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.extend_from_slice(&b[last..]);
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// TS parseLrc(15-31):解析 LRC 文本 → 按 timeMs 稳定排序的行数组。
pub fn parse_lrc(lrc: &str) -> Vec<Value> {
    let mut lines: Vec<Value> = Vec::new();
    for raw in split_lines(lrc) {
        let b = raw.as_bytes();
        // 收集该行全部时间标签(等价 matchAll 的左到右不重叠扫描)
        let mut tags: Vec<(i64, i64, Option<(i64, usize)>)> = Vec::new();
        let mut idx = 0usize;
        while idx < b.len() {
            match try_lrc_tag(b, idx) {
                Some((end, min, sec, frac)) => {
                    tags.push((min, sec, frac));
                    idx = end;
                }
                None => idx += 1,
            }
        }
        if tags.is_empty() {
            continue;
        }
        let text = strip_bracket_groups(raw).trim().to_string();
        if text.is_empty() {
            continue;
        }
        for (min, sec, frac) in tags {
            // TS: frac = parseInt(fracRaw, 10) / 10 ** fracRaw.length(缺省 '0')
            let frac_val = match frac {
                Some((v, digits)) => v as f64 / 10f64.powi(digits as i32),
                None => 0.0,
            };
            let time_ms = js_round((min as f64 * 60.0 + sec as f64 + frac_val) * 1000.0) as i64;
            lines.push(json!({ "timeMs": time_ms, "text": text }));
        }
    }
    sort_lines(&mut lines);
    lines
}

/// 尝试在 `b[0..]` 匹配 YRC/QRC 行头 `\[(\d+),(\d+)\]`,返回匹配结束位置。
fn try_comma_head(b: &[u8]) -> Option<usize> {
    if b.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    take_digits(b, &mut i)?;
    if b.get(i) != Some(&b',') {
        return None;
    }
    i += 1;
    take_digits(b, &mut i)?;
    if b.get(i) != Some(&b']') {
        return None;
    }
    Some(i + 1)
}

/// TS parseYrc(45-94):解析网易云 YRC(格式 A 标准 / 格式 B 逐行 JSON)。
pub fn parse_yrc(yrc: &str) -> Vec<Value> {
    let mut lines: Vec<Value> = Vec::new();
    for raw in split_lines(yrc) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }

        // ---- 格式 B:整行是一个 JSON 对象 ----
        if trimmed.starts_with('{') {
            if let Ok(obj) = serde_json::from_str::<Value>(trimmed) {
                // text = (obj.c ?? []).map(seg => seg?.tx ?? '').join('').trim()
                let mut text = String::new();
                if let Some(arr) = obj.get("c").and_then(Value::as_array) {
                    for seg in arr {
                        if let Some(tx) = seg.get("tx").and_then(Value::as_str) {
                            text.push_str(tx);
                        }
                    }
                }
                let text = text.trim().to_string();
                // TS:typeof obj.t === 'number' && isFinite(obj.t)
                // serde_json 的 Number 恒为有限值(解析期即拒绝 NaN/Infinity),等价。
                let t = match obj.get("t") {
                    Some(n @ Value::Number(_)) => n.clone(),
                    _ => continue,
                };
                if text.is_empty() {
                    continue;
                }
                lines.push(json!({ "timeMs": t, "text": text }));
            }
            // 非法 JSON 行直接跳过,不影响其余行
            continue;
        }

        // ---- 格式 A:\[(\d+),(\d+)\](wStart,wDur,0)word... ----
        let head_end = match try_comma_head(trimmed.as_bytes()) {
            Some(e) => e,
            None => continue,
        };
        let start: i64 = trimmed[1..head_end - 1]
            .split(',')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = &trimmed[head_end..];
        let words = scan_yrc_words(body);
        let text = words
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join("");
        if text.trim().is_empty() {
            continue;
        }
        let words_json: Vec<Value> = words
            .iter()
            .map(|(time_ms, t)| json!({ "timeMs": time_ms, "text": t }))
            .collect();
        let word_times: Vec<Value> = words.iter().map(|(time_ms, _)| json!(time_ms)).collect();
        lines.push(json!({
            "timeMs": start,
            "text": text.trim(),
            "wordTimes": word_times,
            "words": words_json,
        }));
    }
    sort_lines(&mut lines);
    lines
}

/// TS 格式 A 逐字扫描:`/\((\d+),(\d+),\d+\)([^(]*)/g` 的手工等价。
/// 返回 `[(起点ms, 词文本)]`;空词(TS `!wText`)跳过但仍消耗到下一 `(` 前,
/// 与正则 lastIndex 语义一致。
fn scan_yrc_words(body: &str) -> Vec<(i64, String)> {
    let b = body.as_bytes();
    let mut words: Vec<(i64, String)> = Vec::new();
    let mut cursor = 0usize;
    while cursor < b.len() {
        if b[cursor] != b'(' {
            cursor += 1;
            continue;
        }
        let mut j = cursor + 1;
        let (w_start, _) = match take_digits(b, &mut j) {
            Some(v) => v,
            None => {
                cursor += 1;
                continue;
            }
        };
        if b.get(j) != Some(&b',') {
            cursor += 1;
            continue;
        }
        j += 1;
        if take_digits(b, &mut j).is_none() {
            cursor += 1;
            continue;
        }
        if b.get(j) != Some(&b',') {
            cursor += 1;
            continue;
        }
        j += 1;
        if take_digits(b, &mut j).is_none() {
            cursor += 1;
            continue;
        }
        if b.get(j) != Some(&b')') {
            cursor += 1;
            continue;
        }
        j += 1;
        // [^(]*:到下一个 '(' 或行尾
        let text_end = b[j..]
            .iter()
            .position(|&c| c == b'(')
            .map(|p| p + j)
            .unwrap_or(b.len());
        let w_text = &body[j..text_end];
        cursor = text_end;
        if w_text.is_empty() {
            continue;
        }
        words.push((w_start, w_text.to_string()));
    }
    words
}

/// 按 timeMs 数值稳定排序(JS sort 比较器 a.timeMs - b.timeMs;两侧均稳定排序)。
pub(crate) fn sort_lines(lines: &mut [Value]) {
    let key = |v: &Value| v.get("timeMs").and_then(Value::as_f64).unwrap_or(0.0);
    lines.sort_by(|a, b| key(a).total_cmp(&key(b)));
}

/// TS pickLines(197-203):yrc 优先(带逐字才值得),行数不足 lrc 六成回退 lrc。
pub fn pick_lines(ly: &Value) -> Vec<Value> {
    let yrc = ly.get("yrc").and_then(Value::as_str).unwrap_or("");
    let lrc = ly.get("lrc").and_then(Value::as_str).unwrap_or("");
    // TS `ly.yrc ? parseYrc(ly.yrc) : []`:空串为 falsy
    let from_yrc = if yrc.is_empty() { Vec::new() } else { parse_yrc(yrc) };
    let from_lrc = parse_lrc(lrc);
    if !from_yrc.is_empty() && (from_yrc.len() as f64) >= (from_lrc.len() as f64) * 0.6 {
        return from_yrc;
    }
    if !from_lrc.is_empty() {
        from_lrc
    } else {
        from_yrc
    }
}

/// TS hasCharTiming(206-207):wordTimes 或 words 为数组且长度 > 1。
fn has_char_timing(l: &Value) -> bool {
    let wt = l
        .get("wordTimes")
        .and_then(Value::as_array)
        .map(|a| a.len() > 1)
        .unwrap_or(false);
    let words = l
        .get("words")
        .and_then(Value::as_array)
        .map(|a| a.len() > 1)
        .unwrap_or(false);
    wt || words
}

/// TS hasRichTiming(210-216):抽前 12 个非符号行,过半带逐字才算整首逐字。
pub fn has_rich_timing(lines: &[Value]) -> bool {
    if lines.is_empty() {
        return false;
    }
    let sample: Vec<&Value> = lines
        .iter()
        .filter(|l| {
            l.get("text")
                .and_then(Value::as_str)
                .map(|t| t.trim().chars().count() > 1)
                .unwrap_or(false)
        })
        .take(12)
        .collect();
    if sample.is_empty() {
        return false;
    }
    let rich = sample.iter().filter(|l| has_char_timing(l)).count();
    rich >= (sample.len() + 1) / 2 // Math.ceil(sample.length * 0.5)
}

/// 音乐装饰符号集合(TS stripEdgeDecor 的字符类)。
fn is_decor_char(c: char) -> bool {
    c.is_whitespace() || c == '♪' || c == '♫' || c == '♬' || c == '♩' || c == '🎵' || c == '🎶'
}

/// TS stripEdgeDecor(107-113):剥离行首行尾装饰符号;剥完为空则保留原文。
fn strip_edge_decor(text: &str) -> String {
    let t = text
        .trim_matches(is_decor_char)
        .trim()
        .to_string();
    if t.is_empty() {
        text.to_string()
    } else {
        t
    }
}

/// TS stripLines(115-118):带逐字的行不清洗,其余行剥装饰符号。
pub fn strip_lines(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .map(|l| {
            let has_words = l
                .get("words")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if has_words {
                return l.clone();
            }
            let mut out = l.clone();
            if let Some(obj) = out.as_object_mut() {
                let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
                obj.insert("text".to_string(), Value::String(strip_edge_decor(text)));
            }
            out
        })
        .collect()
}

/// TS mergeTranslation(133-188):tlyric 按时间对齐合并进主歌词。
///
/// 1) 宽窗口(3s)收集「最近时间点」偏差样本;2) 样本足够时取偏差**中位数**为整首
/// 基准偏移(超过 500ms 才启用);3) 以「基准偏移 + 1s 容差」重新就近匹配。
pub fn merge_translation(lines: &[Value], tlyric: &str) -> Vec<Value> {
    if tlyric.is_empty() || lines.is_empty() {
        return lines.to_vec();
    }
    let trans = parse_lrc(tlyric);
    if trans.is_empty() {
        return lines.to_vec();
    }

    let keys: Vec<f64> = trans
        .iter()
        .map(|t| t.get("timeMs").and_then(Value::as_f64).unwrap_or(0.0))
        .collect();
    let text_at = |k: usize| -> String {
        trans
            .get(k)
            .and_then(|t| t.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };

    // 有序 keys 里的下界二分,再与前一元素比距离(TS nearestKey 143-158)
    let nearest_key = |target: f64| -> (usize, f64) {
        let mut lo = 0usize;
        let mut hi = keys.len() - 1;
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if keys[mid] < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut best = lo;
        let mut best_d = (keys[lo] - target).abs();
        if lo > 0 && (keys[lo - 1] - target).abs() < best_d {
            best = lo - 1;
            best_d = (keys[lo - 1] - target).abs();
        }
        (best, best_d)
    };

    let line_time = |l: &Value| l.get("timeMs").and_then(Value::as_f64).unwrap_or(0.0);
    let line_text = |l: &Value| -> String {
        l.get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };

    // ---- 1) 收集偏差样本(3s 内且译文与原文不同) ----
    let mut diffs: Vec<f64> = Vec::new();
    for l in lines {
        let (k, d) = nearest_key(line_time(l));
        if d > 3000.0 {
            continue;
        }
        let txt = text_at(k);
        if txt.is_empty() || txt == line_text(l) {
            continue;
        }
        diffs.push(keys[k] - line_time(l));
    }

    // ---- 2) 中位数偏移(样本太少不修正) ----
    let mut offset = 0.0f64;
    let min_needed = std::cmp::max(3, ((lines.len() as f64) * 0.2).floor() as usize);
    if diffs.len() >= min_needed {
        diffs.sort_by(f64::total_cmp);
        let med = diffs[diffs.len() / 2];
        if med.abs() > 500.0 {
            offset = med;
        }
    }

    // ---- 3) 按偏移重新对齐(容差 1s) ----
    const TOL: f64 = 1000.0;
    lines
        .iter()
        .map(|l| {
            let (k, d) = nearest_key(line_time(l) + offset);
            if d > TOL {
                return l.clone();
            }
            let txt = text_at(k);
            if txt.is_empty() || txt == line_text(l) {
                return l.clone();
            }
            let mut out = l.clone();
            if let Some(obj) = out.as_object_mut() {
                obj.insert("trans".to_string(), Value::String(txt));
            }
            out
        })
        .collect()
}

/// 网易云原生歌词主入口(TS getLyrics 330-342 的网易云分支):
/// `getLyricNew → pickLines → stripLines → mergeTranslation`,
/// 产出 `LyricsResult` 形状(`{ lines, provider: "netease", title }`)。
/// 无可用歌词行时返回 None(调用方继续回退其它来源)。
pub async fn get_netease_lyrics_result(song_id: u64, title: &str) -> Option<Value> {
    let ly = netease_lyric::get_netease_lyric(song_id).await.ok()?;
    let mut lines = pick_lines(&ly);
    if lines.is_empty() {
        return None;
    }
    lines = strip_lines(&lines);
    let tlyric = ly.get("tlyric").and_then(Value::as_str).unwrap_or("");
    if !tlyric.is_empty() {
        lines = merge_translation(&lines, tlyric);
    }
    let mut obj = Map::new();
    obj.insert("lines".to_string(), Value::Array(lines));
    obj.insert("provider".to_string(), Value::String("netease".to_string()));
    obj.insert("title".to_string(), Value::String(title.to_string()));
    Some(Value::Object(obj))
}

// ============ 歌词聚合(TS getLyrics 307-427) ============

use super::{netease, qq_lyrics};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// 时间轴 sanity(TS lyricSanity.ts 15-23):返回 None=可信,Some(理由)=否决。
fn assess_timeline_issue(lines: &[Value], duration_sec: f64) -> Option<String> {
    if lines.is_empty() || !duration_sec.is_finite() || duration_sec <= 0.0 {
        return None;
    }
    let last = lines
        .last()
        .and_then(|l| l.get("timeMs"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if last <= 0.0 {
        return None;
    }
    let dur = duration_sec * 1000.0;
    if last > dur + 20_000.0 {
        return Some(format!(
            "last line {}ms 超出时长+20s({}ms)",
            last as i64, dur as i64
        ));
    }
    if last < dur * 0.45 {
        return Some(format!(
            "last line {}ms 早于时长的 45%({}ms)",
            last as i64, dur as i64
        ));
    }
    None
}

static LYRIC_CACHE: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();

fn lyric_cache() -> &'static Mutex<HashMap<String, Value>> {
    static CELL: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str) -> Option<Value> {
    lyric_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(key)
        .cloned()
}

/// TS 421-425:缓存上限 200,满时淘汰插入序最早一条(JS Map 语义,近似 LRU)。
fn cache_put(key: &str, value: Value) {
    let mut map = lyric_cache().lock().unwrap_or_else(|p| p.into_inner());
    if map.len() >= 200 && !map.contains_key(key) {
        if let Some(oldest) = map.keys().next().cloned() {
            map.remove(&oldest);
        }
    }
    map.insert(key.to_string(), value);
}

fn result_of(lines: Vec<Value>, provider: &str, title: &str) -> Value {
    serde_json::json!({ "lines": lines, "provider": provider, "title": title })
}

fn first_time_ms(lines: &[Value]) -> f64 {
    lines
        .first()
        .and_then(|l| l.get("timeMs"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

/// 歌词聚合主入口(TS getLyrics)。
/// 已移植:QQ 原生 QRC / 网易云精确 ID / QQ·酷狗经网易云搜索匹配 / 逐字补齐(来源 1/2)。
/// TODO(P2 后续):QQ 跨平台搜索找词(findQqRichLyrics,等 QQ 搜索接入)、
/// B站 AI 字幕(getVideoSubtitles)、汽水原生词(P5)。
pub async fn get_lyrics(song: &Value) -> Value {
    let song_id = song.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    if let Some(cached) = cache_get(&song_id) {
        return cached;
    }
    let title = song.get("title").and_then(Value::as_str).unwrap_or("").to_string();
    let artist = song.get("artist").and_then(Value::as_str).unwrap_or("").to_string();
    let duration = song.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    let source = song.get("source").and_then(Value::as_str).unwrap_or("");

    let mut result = serde_json::json!({ "lines": [], "provider": "none" });

    // QQ 原生 QRC 逐字歌词:QQMUSIC 源且 mid 已知时最优先
    if source == "QQMUSIC" {
        if let Some(qq_mid) = song.get("qqMid").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            if let Ok(Some(lines)) = qq_lyrics::get_qq_lyric(qq_mid).await {
                if !lines.is_empty() && has_rich_timing(&lines) {
                    result = result_of(strip_lines(&lines), "qq", &title);
                }
            }
        }
    }

    // 有精确 neteaseId 优先取网易云歌词(精确命中的是同一条录音,远比模糊搜索可靠)
    let no_lines_yet = |r: &Value| r["lines"].as_array().map(|a| a.is_empty()).unwrap_or(true);
    if no_lines_yet(&result) {
        if let Some(netease_id) = song.get("neteaseId").and_then(Value::as_u64).filter(|v| *v != 0) {
            if let Ok(ly) = netease_lyric::get_netease_lyric(netease_id).await {
                let mut lines = pick_lines(&ly);
                if !lines.is_empty() {
                    lines = strip_lines(&lines);
                    if let Some(tlyric) = ly.get("tlyric").and_then(Value::as_str) {
                        if !tlyric.is_empty() {
                            lines = merge_translation(&lines, tlyric);
                        }
                    }
                    result = result_of(lines, "netease", &title);
                }
            }
        }
    }

    // TODO(P2 后续): QQ 跨平台搜索找词(findQqRichLyrics)

    // QQ/酷狗无自建歌词:按「标题 歌手」到网易云搜索,艺人匹配为门槛、时长最接近者优先
    if no_lines_yet(&result) && (source == "QQMUSIC" || source == "KUGOU") {
        let first_artist = artist.split(" / ").next().unwrap_or("").trim().to_string();
        if let Ok(r) = netease::search_songs(&format!("{title} {artist}"), 8, 0).await {
            if let Some(songs) = r.get("songs").and_then(Value::as_array) {
                let mut scored: Vec<(i64, &Value)> = songs
                    .iter()
                    .filter(|s| s.get("neteaseId").and_then(Value::as_u64).unwrap_or(0) != 0)
                    .filter(|s| {
                        let sa = s.get("artist").and_then(Value::as_str).unwrap_or("");
                        first_artist.is_empty() || sa.is_empty() || sa.contains(&first_artist)
                    })
                    .map(|s| {
                        let sd = s.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
                        let d = if duration > 0.0 && sd > 0.0 {
                            ((sd - duration).abs() * 1000.0) as i64
                        } else {
                            i64::MAX
                        };
                        (d, s)
                    })
                    .collect();
                scored.sort_by_key(|(d, _)| *d);
                if let Some((_, cand)) = scored.first() {
                    if let Some(nid) = cand.get("neteaseId").and_then(Value::as_u64) {
                        if let Ok(ly) = netease_lyric::get_netease_lyric(nid).await {
                            let mut lines = pick_lines(&ly);
                            if !lines.is_empty()
                                && assess_timeline_issue(&lines, duration).is_none()
                            {
                                lines = strip_lines(&lines);
                                if let Some(tlyric) = ly.get("tlyric").and_then(Value::as_str) {
                                    if !tlyric.is_empty() {
                                        lines = merge_translation(&lines, tlyric);
                                    }
                                }
                                result = result_of(lines, "netease", &title);
                            }
                        }
                    }
                }
            }
        }
    }

    // B站 AI 字幕(TS getLyrics 390-409):由 bili 字幕 hook 提供,
    // 默认未装(bilibili 模块不经此文件静态依赖,避免模块挂载方式的耦合)
    if result["lines"].as_array().map(|a| a.is_empty()).unwrap_or(true) && source == "BILIBILI" {
        let hook = BILI_SUBTITLE_HOOK.get().copied();
        if let Some(f) = hook {
            if let Some((lines, provider)) = f(song).await {
                if !lines.is_empty() {
                    result = result_of(strip_lines(&lines), provider, &title);
                }
            }
        }
    }

    // TODO(P5): QISHUI 原生词

    // 逐字补齐:主来源只有整行时间时,去其它来源找带逐字的版本
    // (TS enrichWithRichTiming 来源 0=QQ 跨平台搜索待接;此处移植来源 1/2)
    let plain_lines_empty = result["lines"].as_array().map(|a| a.is_empty()).unwrap_or(true);
    if !plain_lines_empty && !has_rich_timing(result["lines"].as_array().unwrap()) {
        let base_lines = result["lines"].as_array().cloned().unwrap_or_default();
        let base_count = base_lines.len() as f64;
        let base_first = first_time_ms(&base_lines);

        // 来源 1:QQ 原生 QRC
        if let Some(qq_mid) = song.get("qqMid").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            if let Ok(Some(rich)) = qq_lyrics::get_qq_lyric(qq_mid).await {
                if !rich.is_empty()
                    && has_rich_timing(&rich)
                    && (base_lines.is_empty() || rich.len() as f64 >= (base_count * 0.5).max(4.0))
                    && (base_lines.is_empty() || (first_time_ms(&rich) - base_first).abs() <= 20_000.0)
                    && assess_timeline_issue(&rich, duration).is_none()
                {
                    result["lines"] = Value::Array(strip_lines(&rich));
                }
            }
        }

        // 来源 2:网易云 yrc(同名优先,时长接近度排序)
        let still_plain = !has_rich_timing(result["lines"].as_array().unwrap_or(&Vec::new()));
        if still_plain {
            if let Ok(r) = netease::search_songs(&format!("{title} {artist}"), 8, 0).await {
                if let Some(songs) = r.get("songs").and_then(Value::as_array) {
                    let title_trim = title.trim().to_string();
                    let mut ordered: Vec<&Value> = songs
                        .iter()
                        .filter(|s| s.get("neteaseId").and_then(Value::as_u64).unwrap_or(0) != 0)
                        .collect();
                    ordered.sort_by_key(|s| {
                        let same_title = s
                            .get("title")
                            .and_then(Value::as_str)
                            .map(|t| t.trim() == title_trim)
                            .unwrap_or(false);
                        let sd = s.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
                        let d = if duration > 0.0 && sd > 0.0 {
                            ((sd - duration).abs() * 1000.0) as i64
                        } else {
                            i64::MAX
                        };
                        (if same_title { 0 } else { 1 }, d)
                    });
                    for cand in ordered.into_iter().take(4) {
                        let cd = cand.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
                        if duration > 0.0 && cd > 0.0 && (cd - duration).abs() > 15.0 {
                            continue;
                        }
                        if let Some(nid) = cand.get("neteaseId").and_then(Value::as_u64) {
                            if let Ok(ly) = netease_lyric::get_netease_lyric(nid).await {
                                let yrc = ly.get("yrc").and_then(Value::as_str).unwrap_or("");
                                let rich = if yrc.is_empty() { Vec::new() } else { parse_yrc(yrc) };
                                if rich.is_empty() || !has_rich_timing(&rich) {
                                    continue;
                                }
                                if (rich.len() as f64) < (base_count * 0.5).max(4.0) {
                                    continue;
                                }
                                if !base_lines.is_empty()
                                    && (first_time_ms(&rich) - base_first).abs() > 20_000.0
                                {
                                    continue;
                                }
                                if assess_timeline_issue(&rich, duration).is_some() {
                                    continue;
                                }
                                let out = strip_lines(&rich);
                                let merged = ly
                                    .get("tlyric")
                                    .and_then(Value::as_str)
                                    .filter(|t| !t.is_empty());
                                result["lines"] = match merged {
                                    Some(t) => Value::Array(merge_translation(&out, t)),
                                    None => Value::Array(out),
                                };
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    cache_put(&song_id, result.clone());
    result
}

/// B站 AI 字幕 hook:输入 Song,输出 (歌词行, provider 名)。
/// 由 bilibili 侧在应用启动时注册(`install_bili_subtitle_hook`),
/// 使本模块不静态依赖 bilibili(模块在 lib 与测试两种挂载下都能编译)。
pub type BiliSubtitleHook = fn(&Value) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Option<(Vec<Value>, &'static str)>> + Send>,
>;

static BILI_SUBTITLE_HOOK: OnceLock<BiliSubtitleHook> = OnceLock::new();

/// 注册 B站字幕 hook(幂等;重复注册忽略)。
pub fn install_bili_subtitle_hook(f: BiliSubtitleHook) {
    let _ = BILI_SUBTITLE_HOOK.set(f);
}
