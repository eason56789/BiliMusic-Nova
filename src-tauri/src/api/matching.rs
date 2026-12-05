//! 跨平台同名曲匹配(P3 切片:移植自 Electron 端 `src/main/ipc.ts` 220-330 的
//! 「标题+歌手」搜索打分匹配,供评论/歌词兜底找原曲使用)。
//!
//! 原函数对应关系(ipc.ts 行号):
//! - `normalizeTitle`   (223-228) → [`normalize_title`]
//! - `firstArtist`      (231-236) → [`first_artist`]
//! - `COVER_HINTS`      (239-242) → [`COVER_HINTS`]
//! - `scoreCandidate`   (245-266) → [`score_candidate`]
//! - `pickBestMatch`    (269-282) → [`pick_best_match`]
//! - `findNeteaseMatch` (288-309) → [`find_netease_match`](`pub`,签名与并行任务
//!   预留的 stub 完全一致:`(&serde_json::Value) -> Option<serde_json::Value>`)
//! - `findQqMatch`      (312-330) → [`find_qq_match`](`pub`)
//!
//! 消费形态:ipc.ts 750/799(歌词兜底 `findNeteaseMatch`)与 818(QQ 评论兜底
//! `findQqMatch`);Rust 侧由 commands.rs 的 `api_comments` / `api_lyrics` 聚合层
//! 调用(song 参数即应用统一 Song 形状的 JSON,命中返回已填 `neteaseId` /
//! `qqMid` 的归一化 Song)。
//!
//! 评分语义逐条对齐 TS(数值勿改):
//! - 标题归一化相等 +60;包含关系 +35
//! - 首位歌手包含关系 +25
//! - 时长差 ≤3s +20 / ≤10s +12 / ≤30s +4 / >90s −12
//! - 候选标题「原曲名之外」的部分含翻唱/伴奏等标记 −28
//! - [`pick_best_match`] 挑选门槛 25;两个 find 单查询早退门槛 45
//!
//! 平台差异说明:TS `findQqMatch` 调 `searchQqSongs(q, 1, 20)`(pageSize 20);
//! Rust 复用 [`qq_search::qq_search`](pageSize 固定 30,对齐 ipc.ts `api:qqSearch`
//! 的消费形态),候选池略大,不影响打分与门槛语义。TS `findNeteaseMatch` 调
//! `searchSongs(q, 20, 0)`,与 [`netease::search_songs`] 签名一致。

use std::collections::HashSet;

use serde_json::Value;

use super::netease;
use super::qq_search;

// ============ JS 语义小助手(与 TS 各文件一样内联在本文件) ============

/// JS `String(v ?? '')`:nullish → "",字符串原样,数字按 JS 规则,布尔 → true/false。
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.abs() < 1e15 {
                    format!("{}", f as i64)
                } else {
                    format!("{f}")
                }
            } else {
                String::new()
            }
        }
        // 数组/对象:正常字段不会出现,兜底给 JSON 文本
        _ => v.to_string(),
    }
}

/// `song[key]`(缺失 → Null)。
fn field<'a>(song: &'a Value, key: &str) -> &'a Value {
    song.get(key).unwrap_or(&Value::Null)
}

/// 数值字段读取(TS `src.duration > 0`):缺失/非数字 → 0,与 `undefined > 0`
/// 同为 false。应用统一 Song 的 duration 恒为数字(秒)。
fn num_field(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// JS `\s` 精确字符集(WhiteSpace + 行终止符;Rust `char::is_whitespace` 多含
/// U+0085 等,这里按 ECMAScript 逐字对齐)。
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{0b}'
            | '\u{0c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// JS `String.prototype.trim()`。
fn js_trim(s: &str) -> String {
    s.trim_matches(is_js_space).to_string()
}

/// TS `String.replace(/\s+/g, ' ')`(findNeteaseMatch 289 / findQqMatch 313)。
fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if is_js_space(c) {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

// ============ 括号后缀剥除(TS /[（(【\[][^）)】\]]*[）)】\]]/g) ============

/// 括号对集合:开 `（(【[`,闭 `）)】]`;`[^…]*` 不可跨越闭括号,无闭合时该
/// 开括号按普通字符保留(正则不匹配)。`repl` 为删除(normalizeTitle)或
/// 空格替换(findNeteaseMatch/findQqMatch 的 clean 标题)。
fn remove_bracketed(s: &str, repl: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i], '（' | '(' | '【' | '[') {
            let mut j = i + 1;
            while j < chars.len() && !matches!(chars[j], '）' | ')' | '】' | ']') {
                j += 1;
            }
            if j < chars.len() {
                out.push_str(repl);
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

// ============ 归一化(TS normalizeTitle 223-228) ============

/// 标题标点集:正则字符类 `[\s\-_·,，.。!！?？'"“”‘’:;:、|/\\]` 的逐字转写
/// (冒号在 TS 源文件里重复出现一次,字符集语义不受影响)。
fn is_title_punct(c: char) -> bool {
    matches!(
        c,
        '-'
            | '_'
            | '\u{b7}'
            | ','
            | '\u{ff0c}'
            | '.'
            | '\u{3002}'
            | '!'
            | '\u{ff01}'
            | '?'
            | '\u{ff1f}'
            | '\''
            | '"'
            | '\u{201c}'
            | '\u{201d}'
            | '\u{2018}'
            | '\u{2019}'
            | ':'
            | ';'
            | '\u{3001}'
            | '|'
            | '/'
            | '\\'
    ) || is_js_space(c)
}

/// TS `normalizeTitle`:标题归一化 —— 小写、去括号后缀、标点与空白,便于比较同名曲。
pub fn normalize_title(s: &Value) -> String {
    let lowered = js_string(s).to_lowercase();
    let stripped = remove_bracketed(&lowered, "");
    stripped.chars().filter(|c| !is_title_punct(*c)).collect()
}

// ============ 首歌手(TS firstArtist 231-236) ============

/// 分隔符正则 `/[/、&,，]|\sfeat\.?/i` 的首匹配字节位置。
fn find_first_sep(s: &str) -> Option<usize> {
    let chars: Vec<char> = s.chars().collect();
    let mut byte_pos = 0usize;
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '/' | '、' | '&' | ',' | '，') {
            return Some(byte_pos);
        }
        if is_js_space(c) {
            // `\sfeat\.?`(大小写不敏感):空白 + feat + 可选点
            let m = i + 1;
            let is_feat = m + 4 <= chars.len()
                && ['f', 'e', 'a', 't']
                    .iter()
                    .zip(&chars[m..m + 4])
                    .all(|(f, x)| f.eq_ignore_ascii_case(x));
            if is_feat {
                return Some(byte_pos);
            }
        }
        byte_pos += c.len_utf8();
    }
    None
}

/// TS `firstArtist`:取第一顺位歌手名(多歌手用 / 、& 分隔或 feat. 前拆),trim + 小写。
pub fn first_artist(s: &Value) -> String {
    let s = js_string(s);
    match find_first_sep(&s) {
        Some(pos) => js_trim(&s[..pos]).to_lowercase(),
        None => js_trim(&s).to_lowercase(),
    }
}

// ============ 打分(TS scoreCandidate 245-266) ============

/// TS `COVER_HINTS`:翻唱/伴奏/片段等非原版标记 —— 同名但带这些词的候选降权。
const COVER_HINTS: [&str; 20] = [
    "cover", "翻唱", "原唱", "伴奏", "remix", "dj", "片段", "女声", "男声", "吉他", "钢琴",
    "纯音乐", "抖音", "加速", "慢速", "童声", "合唱", "清唱", "demo", "live版",
];

/// TS `scoreCandidate`:候选匹配打分 —— 标题相似 + 歌手一致 + 时长接近
/// − 非原版降权。返回整数分(全部加减项均为整数,与 TS 数值语义一致)。
pub fn score_candidate(src: &Value, cand: &Value) -> i64 {
    let t1 = normalize_title(field(src, "title"));
    let t2 = normalize_title(field(cand, "title"));
    if t1.is_empty() || t2.is_empty() {
        return -1;
    }
    let mut score: i64 = 0;
    if t1 == t2 {
        score += 60;
    } else if t2.contains(&t1) || t1.contains(&t2) {
        score += 35;
    }
    let a1 = first_artist(field(src, "artist"));
    let a2 = first_artist(field(cand, "artist"));
    if !a1.is_empty() && !a2.is_empty() && (a2.contains(&a1) || a1.contains(&a2)) {
        score += 25;
    }
    let d_src = num_field(src, "duration");
    let d_cand = num_field(cand, "duration");
    if d_src > 0.0 && d_cand > 0.0 {
        let d = (d_cand - d_src).abs();
        if d <= 3.0 {
            score += 20;
        } else if d <= 10.0 {
            score += 12;
        } else if d <= 30.0 {
            score += 4;
        } else if d > 90.0 {
            score -= 12;
        }
    }
    // TS:extra = t2.replace(t1, '') —— JS 字符串 pattern 只替换首个匹配
    let raw = js_string(field(cand, "title")).to_lowercase();
    let extra = t2.replacen(&t1, "", 1);
    if COVER_HINTS
        .iter()
        .any(|h| extra.contains(h.to_lowercase().as_str()) || raw.contains(h))
    {
        score -= 28;
    }
    score
}

// ============ 挑选(TS pickBestMatch 269-282) ============

/// TS `pickBestMatch`:从候选里挑最像原曲的一首(分数 ≥25 才可信),失败返回 None。
/// 并列分数取先到者(TS `>` 严格大于才换)。
pub fn pick_best_match(src: &Value, pool: &[Value]) -> Option<Value> {
    // TS:pool.filter((s) => s && s.title) —— 标题为非空字符串才算可用
    let usable: Vec<&Value> = pool
        .iter()
        .filter(|s| {
            s.get("title")
                .and_then(Value::as_str)
                .map(|t| !t.is_empty())
                .unwrap_or(false)
        })
        .collect();
    let mut best = *usable.first()?;
    let mut best_score = score_candidate(src, best);
    for cand in usable.iter().skip(1) {
        let sc = score_candidate(src, cand);
        if sc > best_score {
            best = cand;
            best_score = sc;
        }
    }
    if best_score >= 25 {
        Some(best.clone())
    } else {
        None
    }
}

// ============ 网易云找原曲(TS findNeteaseMatch 288-309) ============

/// 用「标题 歌手」在网易云找原曲(QQ/酷狗仅元数据歌曲的评论与歌词兜底)。
/// 先用去掉括号后缀的干净标题搜索,再退回完整标题;最后按打分挑最像的。
/// 每轮搜索后若已出现 ≥45 分高置信候选直接早退,省一次搜索。
pub async fn find_netease_match(song: &Value) -> Option<Value> {
    let title = js_string(field(song, "title"));
    let artist = js_string(field(song, "artist"));
    let clean = collapse_spaces(&remove_bracketed(&title, " "));
    let mut queries = [
        format!("{clean} {artist}"),
        format!("{title} {artist}"),
        if clean.is_empty() { title.clone() } else { clean.clone() },
    ];
    for q in queries.iter_mut() {
        *q = js_trim(q);
    }
    let mut seen = HashSet::new();
    let mut pool: Vec<Value> = Vec::new();
    for q in queries.iter() {
        // TS:if (!q || seen.has(q)) continue
        if q.is_empty() || !seen.insert(q.clone()) {
            continue;
        }
        // TS:netease.searchSongs(q, 20, 0);只收 neteaseId > 0 的归一化 Song
        if let Ok(res) = netease::search_songs(q, 20, 0).await {
            for s in res.get("songs").and_then(Value::as_array).into_iter().flatten() {
                if s.get("neteaseId").and_then(Value::as_i64).unwrap_or(0) > 0 {
                    pool.push(s.clone());
                }
            }
        }
        // 首个查询就能挑出高置信候选时直接返回,省一次搜索
        if let Some(hit) = pick_best_match(song, &pool) {
            if score_candidate(song, &hit) >= 45 {
                return Some(hit);
            }
        }
    }
    pick_best_match(song, &pool)
}

// ============ QQ 音乐找原曲(TS findQqMatch 312-330) ============

/// 用「标题 歌手」在 QQ 音乐找原曲(酷狗等歌曲的 QQ 评论兜底)。
/// 与网易云版同构,但只有两个查询(不带第三个纯标题查询)。
pub async fn find_qq_match(song: &Value) -> Option<Value> {
    let title = js_string(field(song, "title"));
    let artist = js_string(field(song, "artist"));
    let clean = collapse_spaces(&remove_bracketed(&title, " "));
    let queries = [
        js_trim(&format!("{clean} {artist}")),
        js_trim(&format!("{title} {artist}")),
    ];
    let mut seen = HashSet::new();
    let mut pool: Vec<Value> = Vec::new();
    for q in queries.iter() {
        if q.is_empty() || !seen.insert(q.clone()) {
            continue;
        }
        // TS:qqmusic.searchQqSongs(q, 1, 20);Rust qq_search 的 pageSize 固定 30
        // (见模块头「平台差异说明」),返回即归一化 Song 数组,全部进池。
        if let Ok(hits) = qq_search::qq_search(q, 1).await {
            if let Some(list) = hits.as_array() {
                pool.extend(list.iter().cloned());
            }
        }
        if let Some(hit) = pick_best_match(song, &pool) {
            if score_candidate(song, &hit) >= 45 {
                return Some(hit);
            }
        }
    }
    pick_best_match(song, &pool)
}
