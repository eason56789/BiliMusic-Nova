//! `api:songDetail` — 歌曲详情弹窗的字段表(TS `src/main/ipc.ts:891-996` 等义移植)。
//!
//! 返回 `ok(Record<string, string>)`:一个「字段名 → 文本值」的有序表,渲染层
//! `SongDetailDialog` 直接按顺序渲染,不做二次解释。因此这里的键名、取值优先级、
//! 乃至「取不到就整行不出现」的行为都必须与 TS 逐条对齐。

use serde_json::{json, Value};

/// TS `formatDuration(sec)`:>=1 小时 `h:mm:ss`,否则 `m:ss`;非法值 `0:00`。
fn format_duration(sec: f64) -> String {
    if !sec.is_finite() || sec <= 0.0 {
        return "0:00".to_string();
    }
    let total = sec.trunc() as i64;
    let s = total.rem_euclid(60);
    let m = total.div_euclid(60);
    let h = m.div_euclid(60);
    if h > 0 {
        format!("{h}:{:02}:{:02}", m.rem_euclid(60), s)
    } else {
        format!("{m}:{s:02}")
    }
}

/// TS `bvidOf(song)`:`(song.bvid ?? song.id).replace(/_p\d+$/, '')`。
fn bvid_of(song: &Value) -> String {
    let raw = song
        .get("bvid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| song.get("id").and_then(Value::as_str))
        .unwrap_or("");
    strip_page_suffix(raw)
}

/// 去掉 `_p12` 形式的分P 后缀。
fn strip_page_suffix(s: &str) -> String {
    let Some(pos) = s.rfind("_p") else {
        return s.to_string();
    };
    let tail = &s[pos + 2..];
    if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
        s[..pos].to_string()
    } else {
        s.to_string()
    }
}

/// Unix 毫秒 → `YYYY-MM-DD`(本地时区不参与:TS 用 `new Date(ms)` 后取本地
/// 年月日,发行时间本身是当天 0 点 UTC,两端结果一致,这里按 UTC 计算)。
fn date_from_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    // Howard Hinnant 的 civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y}-{m:02}-{d:02}")
}

/// 设置里 `downloadedIds` 是否含该 id(TS `getStore().downloadedIds.includes(id)`)。
fn is_downloaded(song_id: &str) -> bool {
    crate::store::get_library()
        .get("downloadedIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().any(|v| v.as_str() == Some(song_id)))
        .unwrap_or(false)
}

/// `api:songDetail(song)` → `ok(rows)`;异常 → `err`。
pub async fn song_detail(song: &Value) -> Value {
    let s = |k: &str| song.get(k).and_then(Value::as_str).unwrap_or("");
    let id = s("id");
    let source = s("source");
    let title = s("title");
    let artist = s("artist");
    let album = song.get("album").and_then(Value::as_str);

    let mut rows: Vec<(String, String)> = Vec::new();
    let mut push = |k: &str, v: String| rows.push((k.to_string(), v));

    push("歌曲名称", title.to_string());
    push("歌手", artist.to_string());
    push("专辑", album.filter(|a| !a.is_empty()).unwrap_or("-").to_string());

    let source_label = match source {
        "NETEASE" => "网易云音乐",
        "BILIBILI" => "哔哩哔哩",
        "QQMUSIC" => "QQ音乐(经B站取流)",
        "KUGOU" => "酷狗音乐(经B站取流)",
        _ => "本地音频",
    };
    push("来源", source_label.to_string());
    push(
        "时长",
        format_duration(song.get("duration").and_then(Value::as_f64).unwrap_or(0.0)),
    );
    push(
        "状态",
        if source == "BILIBILI" {
            "B站视频音频".to_string()
        } else if is_downloaded(&id) {
            "已下载".to_string()
        } else {
            "在线播放".to_string()
        },
    );

    /// 覆盖已有的同名键(TS 的 `rows['来源'] = ...` 语义)。
    fn set(rows: &mut Vec<(String, String)>, k: &str, v: String) {
        if let Some(slot) = rows.iter_mut().find(|(key, _)| key == k) {
            slot.1 = v;
        } else {
            rows.push((k.to_string(), v));
        }
    }

    let netease_id = song.get("neteaseId").and_then(Value::as_i64);
    let qqmid = song.get("qqMid").and_then(Value::as_str).unwrap_or("");

    if let Some(nid) = netease_id {
        // 有 neteaseId 视为网易云原曲(垫底/换源只换音频流):详情显示原曲信息
        set(
            &mut rows,
            "来源",
            if source == "BILIBILI" {
                "网易云音乐(音频来自B站)".to_string()
            } else {
                "网易云音乐".to_string()
            },
        );
        set(
            &mut rows,
            "状态",
            if source == "BILIBILI" {
                "B站音频(仅换源)".to_string()
            } else if is_downloaded(&id) {
                "已下载".to_string()
            } else {
                "在线播放".to_string()
            },
        );
        set(
            &mut rows,
            "链接",
            format!("https://music.163.com/song?id={nid}"),
        );

        // 更详细的歌曲信息:专辑/曲风/发行时间/人气(weapi v3 明细)
        if let Ok(raw) = crate::api::netease::song_detail(&[nid as u64]).await {
            if let Some(detail) = raw.pointer("/songs/0") {
                let album_name = detail
                    .pointer("/al/name")
                    .and_then(Value::as_str)
                    .or_else(|| detail.pointer("/album/name").and_then(Value::as_str));
                if let Some(name) = album_name {
                    set(&mut rows, "专辑", name.to_string());
                }
                set(&mut rows, "歌曲ID", nid.to_string());

                let publish = detail
                    .get("publishTime")
                    .and_then(Value::as_i64)
                    .or_else(|| detail.pointer("/album/publishTime").and_then(Value::as_i64));
                if let Some(ms) = publish.filter(|ms| *ms > 0) {
                    set(&mut rows, "发行时间", date_from_ms(ms));
                }
                if let Some(pop) = detail.get("pop").and_then(Value::as_f64) {
                    set(&mut rows, "人气", format!("{} / 100", pop.round() as i64));
                }
                match detail.get("fee").and_then(Value::as_i64) {
                    Some(1) => set(&mut rows, "付费", "VIP 专享".to_string()),
                    Some(4) => set(&mut rows, "付费", "购买专辑".to_string()),
                    Some(8) => set(&mut rows, "付费", "低音质免费".to_string()),
                    _ => {}
                }
                let artist_id = detail
                    .pointer("/ar/0/id")
                    .and_then(Value::as_i64)
                    .or_else(|| detail.pointer("/artists/0/id").and_then(Value::as_i64));
                if let Some(aid) = artist_id {
                    // TS:失败即跳过(不写这一行)
                    if let Ok(d) = crate::api::netease::artist_detail(aid as u64).await {
                        if let Some(fans) = d.pointer("/artist/fansCount").and_then(Value::as_i64) {
                            set(&mut rows, "歌手粉丝数", fans.to_string());
                        }
                    }
                }
            }
        }
    } else if source == "QQMUSIC" {
        set(&mut rows, "来源", "QQ音乐".to_string());
        set(
            &mut rows,
            "链接",
            if qqmid.is_empty() {
                String::new()
            } else {
                format!("https://y.qq.com/n/ryqq/songDetail/{qqmid}")
            },
        );
        set(
            &mut rows,
            "状态",
            if is_downloaded(&id) {
                "已下载".to_string()
            } else {
                "在线播放".to_string()
            },
        );
        if let Some(qid) = song.get("qqId").and_then(Value::as_i64) {
            set(&mut rows, "歌曲ID", qid.to_string());
        }
        if let Some(fav) = song.get("favCount").and_then(Value::as_i64) {
            set(&mut rows, "收藏数", fav.to_string());
        }
    } else if source == "KUGOU" {
        set(&mut rows, "来源", "酷狗音乐".to_string());
        set(
            &mut rows,
            "状态",
            if is_downloaded(&id) {
                "已下载".to_string()
            } else {
                "在线播放".to_string()
            },
        );
        let hash = song.get("kugouHash").and_then(Value::as_str).unwrap_or("");
        if !hash.is_empty() {
            set(&mut rows, "文件Hash", hash.to_string());
        }
        if let Some(aid) = song.get("kugouAlbumId").and_then(Value::as_str) {
            if !aid.is_empty() {
                set(&mut rows, "专辑ID", aid.to_string());
            }
        }
        // 收藏数:搜索结果里已带(OwnerCount);历史入库的歌再按同名曲补查一次
        let mut fav = song.get("favCount").and_then(Value::as_i64);
        if fav.is_none() && !hash.is_empty() {
            let keyword = format!("{title} {artist}").trim().to_string();
            if let Ok(list) = crate::api::kugou_search::kugou_search(&keyword, 1, 20).await {
                let hit = list.as_array().and_then(|arr| {
                    arr.iter().find(|s| {
                        s.get("kugouHash")
                            .and_then(Value::as_str)
                            .is_some_and(|h| h.eq_ignore_ascii_case(hash))
                    })
                });
                fav = hit.and_then(|h| h.get("favCount")).and_then(Value::as_i64);
            }
        }
        if let Some(fav) = fav {
            set(&mut rows, "收藏数", fav.to_string());
        }
    } else if source == "BILIBILI" && !s("bvid").is_empty() {
        let bvid = bvid_of(song);
        let page = song.get("page").and_then(Value::as_i64).unwrap_or(1);
        let suffix = if page > 1 { format!("?p={page}") } else { String::new() };
        set(
            &mut rows,
            "链接",
            format!("https://www.bilibili.com/video/{bvid}{suffix}"),
        );
        if let Some(detail) = crate::api::bilibili::get_video_detail_data(&bvid).await {
            if let Some(owner) = detail.pointer("/owner/name").and_then(Value::as_str) {
                set(&mut rows, "UP主", owner.to_string());
            }
            let stat = |k: &str| {
                detail
                    .pointer(&format!("/stat/{k}"))
                    .and_then(Value::as_i64)
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "-".to_string())
            };
            set(&mut rows, "播放量", stat("view"));
            set(&mut rows, "点赞", stat("like"));
            set(&mut rows, "收藏", stat("favorite"));
            set(&mut rows, "弹幕", stat("danmaku"));
        }
    } else if let Some(path) = song.get("localPath").and_then(Value::as_str) {
        if !path.is_empty() {
            set(&mut rows, "路径", path.to_string());
        }
    }

    let obj: serde_json::Map<String, Value> = rows
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    json!({ "ok": true, "data": Value::Object(obj) })
}
