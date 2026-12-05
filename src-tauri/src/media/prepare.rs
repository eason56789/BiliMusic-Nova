//! prepareAudio 取流编排(Electron `src/main/audio.ts` `prepareAudio` 395-575 的 Rust 移植)。
//!
//! 已移植分支:LOCAL / NETEASE / QQMUSIC / KUGOU / BILIBILI(含缓存下载)/ QISHUI。
//! 共享管线:
//! - 直链 URL 缓存(对应 TS 340-360:TTL 10/8 分钟、上限 100 条、满时按插入序淘汰最早一条)
//! - 抢占(对应 TS 393-413:同一时刻只保留最新的取流任务;新请求使旧任务失效。
//!   TS 用 `AbortController`,这里用共享 generation 计数器 + [`PrepareGuard`])
//! - `audio:progress` 事件(resolving / downloading / done,载荷与 TS 一致)
//! - 设置读取:`neteaseQuality` 来自 library.json `settings`(只读;TS 默认 `'exhigh'`)
//!
//! # 结构
//!
//! 核心逻辑 [`prepare_audio`] 不依赖 AppHandle(settings 与 progress 回调均为参数),
//! 可在单测中直接驱动;[`prepare_audio_ipc`] 是薄包装(读 library.json + 发事件),
//! 由 commands.rs 后续接线:
//! ```ignore
//! #[tauri::command]
//! async fn audio_prepare(app: AppHandle, song: serde_json::Value, html5_fallback: Option<bool>) ->
//!     Result<serde_json::Value, String> {
//!     media::prepare_audio_ipc(&app, song, html5_fallback.unwrap_or(false)).await
//! }
//! ```
//!
//! # 与 TS 的字段对齐(`src/shared/types.ts` `PreparedAudio`)
//!
//! 返回的 serde Value 只含 TS 实际返回的字段名:`url` / `cachePath` / `quality` /
//! `preview` / `isFragmented`(后两者按分支出现)。错误文本原样透传
//! (`netease-no-source` 由渲染层据此回退到 B 站,不能改写)。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api::{bilibili, kugou_url, netease, qq_url};
use crate::media::cache;
use crate::media::protocol::percent_encode_component;

/// 网易云 CDN 直链带签名会过期(约 20 分钟),缓存需带 TTL,避免重放过期链接
/// (TS `NETEASE_URL_TTL_MS = 10 * 60 * 1000`)。
pub const NETEASE_URL_TTL: Duration = Duration::from_millis(10 * 60 * 1000);

/// QQ vkey / 酷狗直链同样带签名过期,统一 8 分钟 TTL(TS `STREAM_URL_TTL_MS`)。
pub const STREAM_URL_TTL: Duration = Duration::from_millis(8 * 60 * 1000);

/// 直链缓存条目上限:超过时淘汰最早的(键按插入序,基本等价于最旧)
/// (TS `URL_CACHE_MAX = 100`)。
pub const URL_CACHE_MAX: usize = 100;

/// 默认音质档位:store.ts `defaultSettings.neteaseQuality = 'exhigh'`
/// (渲染层设置序 `standard < higher < exhigh < lossless < hires` 中排第 2)。
pub const DEFAULT_NETEASE_QUALITY: u32 = netease::QUALITY_EXHIGH;

// ================= 直链 URL 缓存(TS 340-360) =================

#[derive(Debug, Clone)]
struct CacheEntry {
    url: String,
    quality: String,
    trial: bool,
    at: Instant,
    /// JS Map 按插入序淘汰;HashMap 无序,用单调序号还原插入序。
    /// 更新已有键时 JS Map 不改变其位置(原 seq 保留),只有新增键取新序号。
    seq: u64,
}

/// 单平台直链缓存(对应 TS `neteaseUrlCache: Map<string, {url, quality, at, trial}>`)。
#[derive(Default)]
struct UrlCache {
    map: Mutex<HashMap<String, CacheEntry>>,
    seq: AtomicU64,
}

impl UrlCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, CacheEntry>> {
        // 测试里 panic 会毒化锁:直接取回内部数据(cache.rs 同款处理)
        self.map.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// TS `cachePut`:容量满时先淘汰插入序最早的一条,再写入。
    /// 更新已有键保持原插入位置(JS Map 语义);被淘汰的恰是本键时等价于删除后重插。
    fn put_at(&self, key: &str, url: String, quality: String, trial: bool, at: Instant) {
        let mut map = self.lock();
        if map.len() >= URL_CACHE_MAX {
            if let Some(oldest) = map
                .iter()
                .min_by_key(|(_, e)| e.seq)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        match map.get_mut(key) {
            Some(e) => {
                e.url = url;
                e.quality = quality;
                e.trial = trial;
                e.at = at;
            }
            None => {
                let seq = self.seq.fetch_add(1, Ordering::Relaxed);
                map.insert(
                    key.to_string(),
                    CacheEntry {
                        url,
                        quality,
                        trial,
                        at,
                        seq,
                    },
                );
            }
        }
    }

    fn put(&self, key: &str, url: String, quality: String, trial: bool) {
        self.put_at(key, url, quality, trial, Instant::now());
    }

    /// TS `const fresh = hit && Date.now() - hit.at < TTL ? hit : null`。
    /// `now < at`(测试构造的时钟倒退)视为不新鲜。
    fn get_fresh_at(&self, key: &str, ttl: Duration, now: Instant) -> Option<(String, String, bool)> {
        let map = self.lock();
        let e = map.get(key)?;
        now.checked_duration_since(e.at)
            .filter(|age| *age < ttl)
            .map(|_| (e.url.clone(), e.quality.clone(), e.trial))
    }

    fn get_fresh(&self, key: &str) -> Option<(String, String, bool)> {
        self.get_fresh_at(key, NETEASE_URL_TTL, Instant::now())
    }

    /// TS `neteaseUrlCache.delete(cacheKey)`(过期条目在重取前删除)。
    fn remove(&self, key: &str) {
        self.lock().remove(key);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().len()
    }
}

static NETEASE_URL_CACHE: OnceLock<UrlCache> = OnceLock::new();
static QQ_URL_CACHE: OnceLock<UrlCache> = OnceLock::new();
static KG_URL_CACHE: OnceLock<UrlCache> = OnceLock::new();

fn netease_url_cache() -> &'static UrlCache {
    NETEASE_URL_CACHE.get_or_init(UrlCache::default)
}

fn qq_url_cache() -> &'static UrlCache {
    QQ_URL_CACHE.get_or_init(UrlCache::default)
}

fn kg_url_cache() -> &'static UrlCache {
    KG_URL_CACHE.get_or_init(UrlCache::default)
}

// ================= 抢占(TS 393-413) =================

/// 共享抢占状态:gen 是"当前最新取流任务"的代号,0 表示当前没有最新任务。
struct PreemptState {
    gen: AtomicU64,
}

static PREEMPT: OnceLock<PreemptState> = OnceLock::new();

fn preempt() -> &'static PreemptState {
    PREEMPT.get_or_init(|| PreemptState {
        gen: AtomicU64::new(0),
    })
}

/// 一次 prepareAudio 的取流许可(对应 TS prepareAudio 里的 `currentAbort` 语义)。
///
/// - [`PrepareGuard::acquire`]:成为最新任务,同时使上一个仍未完成的任务失效
///   (TS:`currentAbort?.abort(); currentAbort = ac`);
/// - [`PrepareGuard::is_cancelled`]:是否已被更新的请求抢占(TS:`signal.aborted`);
/// - [`PrepareGuard::cancel`] / Drop:只有自己仍是最新任务时才让位
///   (TS finally:`if (currentAbort === ac) currentAbort = null`)。
pub struct PrepareGuard {
    gen: u64,
}

impl PrepareGuard {
    /// 开始一次新的取流:递增共享代号,旧任务随即全部视为被取消。
    pub fn acquire() -> PrepareGuard {
        let gen = preempt().gen.fetch_add(1, Ordering::AcqRel) + 1;
        PrepareGuard { gen }
    }

    /// 对应 TS `signal.aborted`:共享代号已不是自己的代号 → 被更新的请求抢占。
    pub fn is_cancelled(&self) -> bool {
        preempt().gen.load(Ordering::Acquire) != self.gen
    }

    /// 显式使本次 prepare 失效(等价提前走 TS 的 finally 语义):
    /// 若自己仍是最新任务,代号前移让位;已被抢占时为空操作。
    pub fn cancel(&self) {
        let s = preempt();
        // 前移一位而不是清零:避免清零后新任务取到与自己相同的代号
        let _ = s.gen.compare_exchange(self.gen, self.gen + 1, Ordering::AcqRel, Ordering::Acquire);
    }
}

impl Drop for PrepareGuard {
    fn drop(&mut self) {
        // TS finally:只有自己仍是最新任务时才清空,避免把后来者的 controller 抹掉
        let s = preempt();
        let _ = s.gen.compare_exchange(self.gen, 0, Ordering::AcqRel, Ordering::Acquire);
    }
}

// ================= 设置读取(store.ts defaultSettings) =================

/// 渲染层设置档位字符串 → 档位序号(与 netease.rs 的 QUALITY_* 常量一致)。
fn quality_str_to_level(s: &str) -> Option<u32> {
    match s {
        "standard" => Some(netease::QUALITY_STANDARD),
        "higher" => Some(netease::QUALITY_HIGHER),
        "exhigh" => Some(netease::QUALITY_EXHIGH),
        "lossless" => Some(netease::QUALITY_LOSSLESS),
        "hires" => Some(netease::QUALITY_HIRES),
        _ => None,
    }
}

/// `settings.neteaseQuality` → (档位序号, 档位字符串)。
///
/// library.json 里存的是 TS Settings 的字符串档位(`'exhigh'` 等);
/// 兼容旧存档可能的数字档位(0-4)。缺失/非法 → 默认 exhigh(档位 2),
/// 与 store.ts `defaultSettings.neteaseQuality = 'exhigh'` 一致。
pub fn netease_quality_from_settings(settings: &Value) -> (u32, &'static str) {
    let parsed = match settings.get("neteaseQuality") {
        Some(Value::String(s)) => quality_str_to_level(s),
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|v| *v <= netease::QUALITY_HIRES as u64)
            .map(|v| v as u32),
        _ => None,
    };
    let q = parsed.unwrap_or(DEFAULT_NETEASE_QUALITY);
    (q, netease::level_from_quality(q))
}

// ================= 网易云取流结果解析(TS netease.ts getSongUrl 568-587) =================

/// TS `getSongUrl` 的返回结构。
struct NeteaseUrlInfo {
    url: Option<String>,
    #[allow(dead_code)] // 保留字段:与 TS 返回结构对齐,后续下载分支使用
    type_: String,
    level: String,
    trial: bool,
}

/// JS 真值判定(`!!x`):null/undefined/''/0/NaN/false 为假;数组/对象恒为真。
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false), // NaN → 假
        Some(_) => true, // 数组/对象(JS 语义)
    }
}

/// 从 EAPI `/song/enhance/player/url/v1` 原始响应提取 TS `getSongUrl` 的等价字段:
/// - `url = info?.url ?? null`
/// - `type = info?.type ?? 'mp3'`
/// - `level = info?.level ?? level`(缺省回落请求档位;空串保留,由调用方按 TS
///   `info.level || neteaseQuality` 语义处理)
/// - `trial = !!info?.freeTrialInfo || info?.level === 'trial'`
fn parse_song_url_response(resp: &Value, requested_level: &str) -> NeteaseUrlInfo {
    let info = resp.get("data").and_then(|d| d.get(0));
    let url = info
        .and_then(|i| i.get("url"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|u| !u.is_empty()); // ?? null:JSON 里 url:null 与缺失等价
    let type_ = info
        .and_then(|i| i.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("mp3")
        .to_string();
    let raw_level = info.and_then(|i| i.get("level")).and_then(Value::as_str);
    let level = raw_level.unwrap_or(requested_level).to_string();
    // None(info 缺失或字段缺失)= JS undefined → 假;Some(Value::Null)= JS null → 假
    let trial = js_truthy(info.and_then(|i| i.get("freeTrialInfo"))) || raw_level == Some("trial");
    NeteaseUrlInfo {
        url,
        type_,
        level,
        trial,
    }
}

/// 网易云 level → 中文音质描述(TS `neteaseLevelText`,audio.ts 363-385)。
fn netease_level_text(level: &str, type_: &str) -> String {
    let fmt = if type_.is_empty() {
        String::new()
    } else {
        format!(" {}", type_.to_ascii_uppercase())
    };
    match level {
        "standard" => format!("标准{fmt}"),
        "higher" => format!("较高{fmt}"),
        "exhigh" => format!("极高 320k{fmt}"),
        "lossless" => format!("无损{fmt}"),
        "hires" => format!("Hi-Res{fmt}"),
        "jyeffect" => format!("高清环绕声{fmt}"),
        "sky" => format!("沉浸环绕声{fmt}"),
        "jymaster" => format!("超清母带{fmt}"),
        other => format!("{other}{fmt}"),
    }
}

/// 网易云直链 → 代理 URL(对应 TS audio.ts 452:
/// `bmedia://proxy/?url=${encodeURIComponent(direct)}`;网易云分支不带 referer,
/// 与 QQ/酷狗分支不同,代理层命中 CDN 白名单后按需补头)。
fn netease_proxy_url(direct: &str) -> String {
    format!("bmedia://proxy/?url={}", percent_encode_component(direct))
}

/// 本地文件 → bmedia://local URL(TS audio.ts 426:
/// `bmedia://local/?path=${encodeURIComponent(song.localPath)}`)。
fn local_media_url(path: &str) -> String {
    format!("bmedia://local/?path={}", percent_encode_component(path))
}

/// BILIBILI 缓存下载(TS `downloadToCache` 275-337):
/// 流式落盘 + 进度节流 200ms + 取消/错误时删除半截文件。返回是否成功。
async fn download_to_cache(
    url: &str,
    cache_path: &Path,
    referer: &str,
    guard: &PrepareGuard,
    on_progress: Option<&(dyn Fn(Value) + Send + Sync)>,
) -> bool {
    // TS UA 是这个固定串(无 Chrome token),保持一致
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";
    let client = crate::api::http::client();
    let resp = match client
        .get(url)
        .header("User-Agent", ua)
        .header("Referer", referer)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return false,
    };
    if !resp.status().is_success() {
        return false;
    }
    let total = resp
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    // 先建临时文件再 rename?TS 直接写目标路径+失败删除,这里保持一致
    let mut file = match std::fs::File::create(cache_path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    use std::io::Write;
    let mut received: i64 = 0;
    let mut last_report = Instant::now() - Duration::from_millis(200);
    let mut stream = resp;
    loop {
        if guard.is_cancelled() {
            // TS:中断后删半截文件
            let _ = std::fs::remove_file(cache_path);
            return false;
        }
        let chunk = match tokio::time::timeout(Duration::from_secs(30), stream.chunk()).await {
            Ok(Ok(Some(b))) => b,
            Ok(Ok(None)) => break,
            Ok(Err(_)) | Err(_) => {
                let _ = std::fs::remove_file(cache_path);
                return false;
            }
        };
        if file.write_all(&chunk).is_err() {
            let _ = std::fs::remove_file(cache_path);
            return false;
        }
        received += chunk.len() as i64;
        let now = Instant::now();
        if let Some(cb) = on_progress {
            if now.duration_since(last_report) > Duration::from_millis(200) {
                last_report = now;
                cb(json!({ "stage": "downloading", "received": received, "total": total }));
            }
        }
    }
    if file.flush().is_err() {
        let _ = std::fs::remove_file(cache_path);
        return false;
    }
    if let Some(cb) = on_progress {
        cb(json!({ "stage": "downloading", "received": received, "total": total }));
    }
    true
}

/// QISHUI 直链 → `PreparedAudio`(TS audio.ts 566-573)。
///
/// - `url`:`bmedia://proxy/?url=<enc>&referer=<enc https://qishui.douyin.com/>`
/// - `quality`:`preview ? '试听' : info.quality`
///
/// 注意 TS 的 QISHUI 分支**不**返回 `preview` 字段(仅用 quality 文案表达试听)。
fn qishui_prepared_audio(info: &Value) -> Value {
    let direct = info["url"].as_str().unwrap_or_default();
    let preview = info["preview"].as_bool().unwrap_or(false);
    let quality = info["quality"].as_str().unwrap_or_default();
    json!({
        "url": format!(
            "bmedia://proxy/?url={}&referer={}",
            percent_encode_component(direct),
            percent_encode_component("https://qishui.douyin.com/")
        ),
        "quality": if preview { "试听" } else { quality },
    })
}

// ================= 核心 prepareAudio(TS audio.ts 395-575) =================

/// prepareAudio 核心(LOCAL + NETEASE 分支)。不依赖 AppHandle:
/// - `settings`:library.json 的 `settings` 对象(只读;本函数永不写回)
/// - `progress_cb`:`audio:progress` 事件钩子(收到 serde Value 载荷;
///   IPC 包装层将其转发给渲染层,BILIBILI 缓存下载阶段沿用同一 hook)
///
/// 抢占:进入即抢占(`PrepareGuard::acquire`),函数结束时按 TS finally 语义让位。
pub async fn prepare_audio(
    settings: &Value,
    song: &Value,
    html5_fallback: bool,
    progress_cb: Option<&(dyn Fn(Value) + Send + Sync)>,
) -> Result<Value, String> {
    // html5_fallback:BILIBILI 分支的 preferHtml5(html5 兜底整段 MP4)
                            // 抢占:取消上一个仍在进行的取流(TS:currentAbort?.abort())
    let _guard = PrepareGuard::acquire();

    let source = song.get("source").and_then(Value::as_str).unwrap_or("");
    // ---- LOCAL 分支(TS 422-430) ----
    if source == "LOCAL" {
        let local_path = song
            .get("localPath")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty());
        if let Some(local_path) = local_path {
            if Path::new(local_path).exists() {
                // 播放即登记:bmedia://local 只放行登记过的本地路径
                cache::register_local_path(local_path);
                return Ok(json!({
                    "url": local_media_url(local_path),
                    "cachePath": local_path,
                    "quality": "本地文件",
                }));
            }
        }
        // path 缺失或文件不存在:TS 穿透所有分支后抛 unsupported song
        return Err("unsupported song".into());
    }

    // ---- NETEASE 分支(TS 432-459) ----
    if source == "NETEASE" {
        // TS: song.neteaseId 真值判定(0 视为缺失)
        let song_id = song
            .get("neteaseId")
            .and_then(Value::as_u64)
            .filter(|id| *id != 0);
        if let Some(song_id) = song_id {
            if let Some(cb) = progress_cb {
                cb(json!({ "stage": "resolving" }));
            }
            let (quality_num, quality_str) = netease_quality_from_settings(settings);
            let cache_key = format!("{song_id}@{quality_str}");
            let cached = netease_url_cache().get_fresh(&cache_key);
            let mut direct = cached.as_ref().map(|(u, _, _)| u.clone());
            let mut quality = cached
                .as_ref()
                .map(|(_, q, _)| q.clone())
                .unwrap_or_default();
            let mut trial = cached.as_ref().map(|(_, _, t)| *t).unwrap_or(false);
            if direct.is_none() {
                if cached.is_some() {
                    netease_url_cache().remove(&cache_key); // 过期条目删除
                }
                let resp = netease::get_song_url(song_id, quality_num)
                    .await
                    .map_err(|e| e.0)?; // 网络错误原样透传(TS:reject 上抛)
                let info = parse_song_url_response(&resp, quality_str);
                direct = info.url.clone();
                trial = info.trial;
                // 试听片段:音质描述带「试听」前缀,渲染层据此跨平台换完整音源
                // TS: quality = (trial ? '试听 ' : '') + neteaseLevelText(info.level || neteaseQuality, info.type)
                let level_for_text = if info.level.is_empty() {
                    quality_str
                } else {
                    info.level.as_str()
                };
                quality = format!(
                    "{}{}",
                    if trial { "试听 " } else { "" },
                    netease_level_text(level_for_text, &info.type_)
                );
                if let Some(d) = &direct {
                    netease_url_cache().put(&cache_key, d.clone(), quality.clone(), trial);
                }
            }
            if let Some(d) = direct {
                // 部分链接为 http,统一走代理避免混合内容问题
                return Ok(json!({
                    "url": netease_proxy_url(&d),
                    "quality": if quality.is_empty() {
                        netease_level_text(quality_str, "")
                    } else {
                        quality
                    },
                    "preview": trial,
                }));
            }
            // 网易云无音源 → 由调用方回退到 B 站(错误文本必须原样透传)
            return Err("netease-no-source".into());
        }
    }

    // ---- QQ 音乐分支(TS 461-480:vkey 直链,免费/试听曲目可用) ----
    if source == "QQMUSIC" {
        let qq_mid = song.get("qqMid").and_then(Value::as_str).filter(|s| !s.is_empty());
        if let Some(qq_mid) = qq_mid {
            if let Some(cb) = progress_cb {
                cb(json!({ "stage": "resolving" }));
            }
            let cache_key = format!("qq:{qq_mid}");
            let now = Instant::now();
            let cached = qq_url_cache().get_fresh_at(&cache_key, STREAM_URL_TTL, now);
            let mut info = cached
                .as_ref()
                .map(|(u, q, _)| json!({ "url": u, "quality": q }));
            if info.is_none() {
                if cached.is_some() {
                    qq_url_cache().remove(&cache_key);
                }
                // TS audio.ts 只传 songmid 一个参数(quality 交由 qqmusic.ts 内部处理)
                let fetched = qq_url::get_qq_song_url(qq_mid, "")
                    .await
                    .map_err(|e| e.0)?;
                if js_truthy(Some(&fetched)) {
                    qq_url_cache().put(
                        &cache_key,
                        fetched["url"].as_str().unwrap_or_default().to_string(),
                        fetched["quality"].as_str().unwrap_or_default().to_string(),
                        false,
                    );
                    info = Some(fetched);
                }
            }
            if let Some(info) = info {
                let url = info["url"].as_str().unwrap_or_default();
                let quality = info["quality"].as_str().unwrap_or_default();
                return Ok(json!({
                    "url": format!(
                        "bmedia://proxy/?url={}&referer={}",
                        percent_encode_component(url),
                        percent_encode_component("https://y.qq.com/")
                    ),
                    "quality": quality,
                }));
            }
            return Err("qq-no-source".into());
        }
    }

    // ---- 酷狗分支(TS 482-501:免费曲目直链) ----
    if source == "KUGOU" {
        let kugou_hash = song
            .get("kugouHash")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if let Some(kugou_hash) = kugou_hash {
            if let Some(cb) = progress_cb {
                cb(json!({ "stage": "resolving" }));
            }
            let cache_key = format!("kg:{kugou_hash}");
            let now = Instant::now();
            let cached = kg_url_cache().get_fresh_at(&cache_key, STREAM_URL_TTL, now);
            let mut info = cached
                .as_ref()
                .map(|(u, q, _)| json!({ "url": u, "quality": q }));
            if info.is_none() {
                if cached.is_some() {
                    kg_url_cache().remove(&cache_key);
                }
                let fetched = kugou_url::get_kugou_song_url(kugou_hash)
                    .await
                    .map_err(|e| e.0)?;
                if js_truthy(Some(&fetched)) {
                    kg_url_cache().put(
                        &cache_key,
                        fetched["url"].as_str().unwrap_or_default().to_string(),
                        fetched["quality"].as_str().unwrap_or_default().to_string(),
                        false,
                    );
                    info = Some(fetched);
                }
            }
            if let Some(info) = info {
                let url = info["url"].as_str().unwrap_or_default();
                let quality = info["quality"].as_str().unwrap_or_default();
                return Ok(json!({
                    "url": format!(
                        "bmedia://proxy/?url={}&referer={}",
                        percent_encode_component(url),
                        percent_encode_component("https://www.kugou.com/")
                    ),
                    "quality": quality,
                }));
            }
            return Err("kugou-no-source".into());
        }
    }

    // ---- BILIBILI 分支(TS 503-561:DASH 解析 → 缓存下载 → 失败回退代理) ----
    if source == "BILIBILI" {
        let bvid_raw = song
            .get("bvid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| song.get("id").and_then(Value::as_str))
            .unwrap_or_default();
        if !bvid_raw.is_empty() {
            let bvid = bilibili::bvid_from_song_id(bvid_raw);
            let page = song
                .get("page")
                .and_then(Value::as_u64)
                .filter(|p| *p > 0)
                .map(|p| p as u32)
                .unwrap_or_else(|| bilibili::page_from_song_id(bvid_raw));
            if let Some(cb) = progress_cb {
                cb(json!({ "stage": "resolving" }));
            }
            let cid = bilibili::get_cid_for_page(&bvid, page)
                .await
                .map_err(|e| e.0)?;
            if cid <= 0 {
                return Err("no-cid".into());
            }
            let suffix = if page > 1 {
                format!("_p{page}")
            } else {
                String::new()
            };
            // 缓存命中:默认按 .m4s → .mp4 顺序;html5Fallback 重试只找 .mp4 ——
            // WebView2 的 <audio> 不支持 B站 DASH 音频 fMP4(实测 code 4),
            // html5 重试若仍命中旧 .m4s 会死循环回退。
            let cache_dir = match cache::cache_dir() {
                Some(d) => d,
                None => return Err("no-cache-dir".into()),
            };
            let mp4_name = format!("{bvid}{suffix}.mp4");
            let m4s_name = format!("{bvid}{suffix}.m4s");
            let probe: Vec<String> = if html5_fallback {
                vec![mp4_name]
            } else {
                vec![m4s_name, mp4_name]
            };
            let cached = probe
                .iter()
                .map(|n| cache_dir.join(n))
                .find(|p| {
                    std::fs::metadata(p)
                        .map(|m| m.len() > 10240)
                        .unwrap_or(false)
                });
            if let Some(cached) = cached {
                if let Some(cb) = progress_cb {
                    cb(json!({ "stage": "done" }));
                }
                let cached_str = cached.to_string_lossy().to_string();
                let quality = if cached_str.ends_with(".mp4") {
                    "标准 128k"
                } else {
                    "B站音频"
                };
                return Ok(json!({
                    "url": local_media_url(&cached_str),
                    "cachePath": cached_str,
                    "quality": quality,
                }));
            }
            let resolved = bilibili::resolve_play_url(&bvid, Some(cid), html5_fallback)
                .await
                .map_err(|e| e.0)?;
            let resolved_url = resolved["url"].as_str().unwrap_or_default().to_string();
            if resolved_url.is_empty() {
                return Err("no-audio-url".into());
            }
            let has_video = resolved["has_video"].as_bool().unwrap_or(false);
            let quality = resolved["quality"].as_str().unwrap_or_default().to_string();
            let fragmented = resolved["fragmented"].as_bool().unwrap_or(false);
            // 落盘后缀跟真实容器走:durl/html5 是整段 MP4,dashAudio 才是纯音频
            let cache_path = cache_dir.join(format!(
                "{bvid}{suffix}.{}",
                if has_video { "mp4" } else { "m4s" }
            ));
            // 取消后立刻退出:不再落到下面的"边播边代理"
            if _guard.is_cancelled() {
                return Err("aborted".into());
            }
            let ok = download_to_cache(&resolved_url, &cache_path, "https://www.bilibili.com/", &_guard, progress_cb).await;
            if _guard.is_cancelled() {
                return Err("aborted".into());
            }
            let downloaded_size = std::fs::metadata(&cache_path).map(|m| m.len()).unwrap_or(0);
            if ok && downloaded_size > 10240 {
                if let Some(cb) = progress_cb {
                    cb(json!({ "stage": "done" }));
                }
                // 落盘成功后顺手把缓存压回上限以内
                let _pruned = cache::prune_cache().await;
                let cache_path_str = cache_path.to_string_lossy().to_string();
                return Ok(json!({
                    "url": local_media_url(&cache_path_str),
                    "cachePath": cache_path_str,
                    "quality": quality,
                }));
            }
            // 下载失败 → 边播边代理
            if let Some(cb) = progress_cb {
                cb(json!({ "stage": "done" }));
            }
            return Ok(json!({
                "url": format!(
                    "bmedia://proxy/?url={}&referer={}",
                    percent_encode_component(&resolved_url),
                    percent_encode_component("https://www.bilibili.com/")
                ),
                "isFragmented": fragmented,
                "quality": quality,
            }));
        }
    }

    // ---- 汽水音乐分支(TS audio.ts 564-573) ----
    // 平台明文直链;VIP 曲返回试听片段(preview=true),音质显示「试听」,
    // 渲染层据此走跨平台垫底。
    if source == "QISHUI" {
        let qishui_id = song
            .get("qishuiId")
            .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
            .filter(|s| !s.is_empty());
        if let Some(qishui_id) = qishui_id {
            if let Some(cb) = progress_cb {
                cb(json!({ "stage": "resolving" }));
            }
            // TS: if (!info) throw new Error('qishui-no-source')
            let Some(info) = crate::api::qishui::get_audio_url(&qishui_id).await else {
                return Err("qishui-no-source".into());
            };
            if let Some(cb) = progress_cb {
                cb(json!({ "stage": "done" }));
            }
            return Ok(qishui_prepared_audio(&info));
        }
    }

    Err("unsupported song".into())
}

// ================= IPC 包装(读 library.json + 发事件) =================

/// 只读 library.json 的 `settings` 对象。文件缺失/损坏时返回 Null
/// (`netease_quality_from_settings` 对 Null 回落默认档位)。绝不写回。
async fn read_library_settings(app: &tauri::AppHandle) -> Value {
    use tauri::Manager;
    let Ok(data_dir) = app.path().app_data_dir() else {
        return Value::Null;
    };
    let path = data_dir.join("library.json");
    // tokio 未启用 fs feature:std::fs 挪进 blocking 线程池(cache.rs 同款约定)
    tokio::task::spawn_blocking(move || {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|root| root.get("settings").cloned())
            .unwrap_or(Value::Null)
    })
    .await
    .unwrap_or(Value::Null)
}

/// commands.rs 接线用的薄包装(对应 ipc.ts 992-1005 的 `audio:prepare` handler):
/// 读 library.json settings(只读)+ 把进度钩子转成渲染层 `audio:progress` 事件。
pub async fn prepare_audio_ipc(
    app: &tauri::AppHandle,
    song: serde_json::Value,
    html5_fallback: bool,
) -> Result<serde_json::Value, String> {
    let settings = read_library_settings(app).await;
    let emitter = app.clone();
    let on_progress = move |p: Value| {
        // 窗口销毁竞态:emit 失败静默忽略(TS:sender.isDestroyed 检查的等价兜底)
        use tauri::Emitter;
        let _ = emitter.emit("audio:progress", p);
    };
    prepare_audio(&settings, &song, html5_fallback, Some(&on_progress)).await
}

// ================= 单元测试 =================

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- URL 缓存:TTL ----------

    #[test]
    fn url_cache_ttl_expiry() {
        let cache = UrlCache::default();
        let now = Instant::now();
        // 写入"10 分钟前"的条目:超过 TTL → 不新鲜
        let old = now.checked_sub(Duration::from_secs(11 * 60)).unwrap();
        cache.put_at("347230@exhigh", "https://cdn/x.flac".into(), "无损".into(), false, old);
        assert_eq!(cache.len(), 1);
        assert!(cache.get_fresh_at("347230@exhigh", NETEASE_URL_TTL, now).is_none());

        // 写入"9 分钟前"的条目:仍在 TTL 内 → 命中且字段完整
        let recent = now.checked_sub(Duration::from_secs(9 * 60)).unwrap();
        cache.put_at(
            "347230@exhigh",
            "https://cdn/y.flac".into(),
            "极高 320k".into(),
            true,
            recent,
        );
        let (url, quality, trial) = cache
            .get_fresh_at("347230@exhigh", NETEASE_URL_TTL, now)
            .expect("fresh entry");
        assert_eq!(url, "https://cdn/y.flac");
        assert_eq!(quality, "极高 320k");
        assert!(trial);

        // 恰好等于 TTL 边界:TS 是严格小于(<),达到即过期
        let boundary = now.checked_sub(NETEASE_URL_TTL).unwrap();
        cache.put_at("k@exhigh", "u".into(), "q".into(), false, boundary);
        assert!(cache.get_fresh_at("k@exhigh", NETEASE_URL_TTL, now).is_none());
    }

    // ---------- URL 缓存:上限淘汰(插入序) ----------

    #[test]
    fn url_cache_evicts_oldest_at_capacity() {
        let cache = UrlCache::default();
        for i in 0..URL_CACHE_MAX {
            cache.put(&format!("key{i}"), format!("url{i}"), "q".into(), false);
        }
        assert_eq!(cache.len(), URL_CACHE_MAX);
        assert!(cache.get_fresh("key0").is_some());

        // 第 101 条:淘汰最早插入的 key0
        cache.put("overflow", "u".into(), "q".into(), false);
        assert_eq!(cache.len(), URL_CACHE_MAX);
        assert!(cache.get_fresh("key0").is_none(), "oldest entry evicted");
        assert!(cache.get_fresh("key1").is_some());
        assert!(cache.get_fresh("overflow").is_some());

        // JS Map 语义:更新已有键不改变插入位置 —— 刷新 key1 后,
        // 再溢出一条应淘汰插入序第二老的 key2,而不是被刷新过的 key1
        cache.put("key1", "url1-refreshed".into(), "q".into(), false);
        cache.put("overflow2", "u".into(), "q".into(), false);
        assert!(cache.get_fresh("key1").is_some());
        assert_eq!(
            cache.get_fresh("key1").unwrap().0,
            "url1-refreshed",
            "refresh keeps original position"
        );
        assert!(cache.get_fresh("key2").is_none(), "next-oldest evicted");
        assert!(cache.get_fresh("key3").is_some());
    }

    #[test]
    fn url_cache_remove_and_miss() {
        let cache = UrlCache::default();
        assert!(cache.get_fresh("nope").is_none());
        cache.put("a", "u".into(), "q".into(), false);
        cache.remove("a");
        assert!(cache.get_fresh("a").is_none());
        assert_eq!(cache.len(), 0);
    }

    // ---------- 网易云 URL 构造 ----------

    #[test]
    fn netease_proxy_url_encoding() {
        // encodeURIComponent 语义(protocol.rs 的百分号编码单测已验证编码器本身)
        assert_eq!(
            netease_proxy_url("https://m704.music.126.net/2026/x.flac?a=1&b=2"),
            "bmedia://proxy/?url=https%3A%2F%2Fm704.music.126.net%2F2026%2Fx.flac%3Fa%3D1%26b%3D2"
        );
        // 网易云分支不带 referer(与 TS audio.ts 452 一致)
        assert!(!netease_proxy_url("https://m704.music.126.net/a.mp3").contains("referer"));
    }

    #[test]
    fn qishui_prepared_audio_matches_ts() {
        // TS audio.ts 566-573:代理 + referer=https://qishui.douyin.com/,quality 全量透传
        let info = json!({
            "url": "https://v26-web.douyinvod.com/abc/x.mp3?sign=1&t=2",
            "quality": "standard",
            "preview": false,
        });
        let out = qishui_prepared_audio(&info);
        assert_eq!(
            out["url"],
            json!(format!(
                "bmedia://proxy/?url={}&referer={}",
                percent_encode_component("https://v26-web.douyinvod.com/abc/x.mp3?sign=1&t=2"),
                percent_encode_component("https://qishui.douyin.com/")
            ))
        );
        assert_eq!(out["quality"], json!("standard"));
        // QISHUI 分支不返回 preview 字段(只有 quality 文案表达试听)
        assert!(out.get("preview").is_none());

        // preview → quality 固定为「试听」(忽略原始 quality)
        let info = json!({"url": "https://v3.douyinvod.com/p.mp3", "quality": "hires", "preview": true});
        let out = qishui_prepared_audio(&info);
        assert_eq!(out["quality"], json!("试听"));
    }

    #[test]
    fn local_media_url_encoding() {
        assert_eq!(
            local_media_url("C:\\Users\\音乐\\test.flac"),
            "bmedia://local/?path=C%3A%5CUsers%5C%E9%9F%B3%E4%B9%90%5Ctest.flac"
        );
    }

    // ---------- getSongUrl 响应解析(trial / level / type) ----------

    #[test]
    fn parse_song_url_response_fields() {
        // 正常无损:freeTrialInfo 缺失 → 非试听
        let resp: Value = serde_json::from_str(
            r#"{"code":200,"data":[{"url":"https://m7/x.flac","type":"flac","level":"lossless"}]}"#,
        )
        .unwrap();
        let info = parse_song_url_response(&resp, "exhigh");
        assert_eq!(info.url.as_deref(), Some("https://m7/x.flac"));
        assert_eq!(info.type_, "flac");
        assert_eq!(info.level, "lossless");
        assert!(!info.trial);

        // 试听片段:freeTrialInfo 存在(数组恒真,空数组也是真,与 JS 一致)
        let resp: Value = serde_json::from_str(
            r#"{"code":200,"data":[{"url":"https://m7/x.mp3","type":"mp3","level":"standard","freeTrialInfo":[20]}]}"#,
        )
        .unwrap();
        let info = parse_song_url_response(&resp, "exhigh");
        assert!(info.trial);

        // level === 'trial' 也算试听
        let resp: Value = serde_json::from_str(
            r#"{"code":200,"data":[{"url":"https://m7/x.mp3","type":"mp3","level":"trial"}]}"#,
        )
        .unwrap();
        assert!(parse_song_url_response(&resp, "exhigh").trial);

        // 缺 data[0] / url:null → 无音源;level/type 回落默认
        let resp: Value = serde_json::from_str(r#"{"code":200,"data":[]}"#).unwrap();
        let info = parse_song_url_response(&resp, "exhigh");
        assert_eq!(info.url, None);
        assert_eq!(info.type_, "mp3");
        assert_eq!(info.level, "exhigh");
        let resp: Value =
            serde_json::from_str(r#"{"code":200,"data":[{"url":null,"level":"lossless"}]}"#).unwrap();
        assert_eq!(parse_song_url_response(&resp, "exhigh").url, None);
    }

    #[test]
    fn netease_level_text_matches_ts() {
        assert_eq!(netease_level_text("standard", "mp3"), "标准 MP3");
        assert_eq!(netease_level_text("higher", ""), "较高");
        assert_eq!(netease_level_text("exhigh", "mp3"), "极高 320k MP3");
        assert_eq!(netease_level_text("lossless", "flac"), "无损 FLAC");
        assert_eq!(netease_level_text("hires", "flac"), "Hi-Res FLAC");
        assert_eq!(netease_level_text("jyeffect", ""), "高清环绕声");
        assert_eq!(netease_level_text("sky", ""), "沉浸环绕声");
        assert_eq!(netease_level_text("jymaster", ""), "超清母带");
        assert_eq!(netease_level_text("unknown-level", ""), "unknown-level");
        // 试听前缀(TS: (trial ? '试听 ' : '') + neteaseLevelText(...))
        assert_eq!(format!("试听 {}", netease_level_text("standard", "mp3")), "试听 标准 MP3");
    }

    // ---------- 设置读取:quality 解析 ----------

    #[test]
    fn settings_quality_defaults_when_missing() {
        // settings 缺 neteaseQuality 字段 → 默认 exhigh(档位 2)
        assert_eq!(
            netease_quality_from_settings(&json!({})),
            (netease::QUALITY_EXHIGH, "exhigh")
        );
        // settings 为 Null(library.json 缺失/损坏时包装层传入)→ 默认
        assert_eq!(
            netease_quality_from_settings(&Value::Null),
            (netease::QUALITY_EXHIGH, "exhigh")
        );
    }

    #[test]
    fn settings_quality_defaults_when_invalid() {
        // 非法字符串 / 越界数字 / 错误类型 → 默认
        for bad in [
            json!({"neteaseQuality": "flac"}),
            json!({"neteaseQuality": ""}),
            json!({"neteaseQuality": 9}),
            json!({"neteaseQuality": -1}),
            json!({"neteaseQuality": true}),
            json!({"neteaseQuality": ["exhigh"]}),
        ] {
            assert_eq!(
                netease_quality_from_settings(&bad),
                (netease::QUALITY_EXHIGH, "exhigh"),
                "bad value should fall back to default: {bad}"
            );
        }
    }

    #[test]
    fn settings_quality_parses_all_valid_levels() {
        assert_eq!(
            netease_quality_from_settings(&json!({"neteaseQuality": "standard"})),
            (netease::QUALITY_STANDARD, "standard")
        );
        assert_eq!(
            netease_quality_from_settings(&json!({"neteaseQuality": "higher"})),
            (netease::QUALITY_HIGHER, "higher")
        );
        assert_eq!(
            netease_quality_from_settings(&json!({"neteaseQuality": "exhigh"})),
            (netease::QUALITY_EXHIGH, "exhigh")
        );
        assert_eq!(
            netease_quality_from_settings(&json!({"neteaseQuality": "lossless"})),
            (netease::QUALITY_LOSSLESS, "lossless")
        );
        assert_eq!(
            netease_quality_from_settings(&json!({"neteaseQuality": "hires"})),
            (netease::QUALITY_HIRES, "hires")
        );
        // 旧存档兼容:数字档位
        assert_eq!(
            netease_quality_from_settings(&json!({"neteaseQuality": 4})),
            (netease::QUALITY_HIRES, "hires")
        );
    }

    // ---------- 抢占语义 ----------

    #[test]
    fn prepare_guard_preempts_previous() {
        // 抢占计数器是进程级全局:与其它调用 prepare_audio 的测试互斥,
        // 否则并行测试的 acquire 会打乱本用例的先后关系
        let _serial = crate::media::test_lock();
        // 新请求使旧任务失效(TS:currentAbort?.abort())
        let first = PrepareGuard::acquire();
        assert!(!first.is_cancelled());
        let second = PrepareGuard::acquire();
        assert!(first.is_cancelled(), "previous prepare must be preempted");
        assert!(!second.is_cancelled());
        // 旧任务结束不让位(TS finally:只有自己仍是最新才清空)
        drop(first);
        assert!(!second.is_cancelled());
    }

    #[test]
    fn prepare_guard_drop_clears_only_when_latest() {
        let _serial = crate::media::test_lock();
        let a = PrepareGuard::acquire();
        drop(a); // 自己是最新 → 让位
        let b = PrepareGuard::acquire();
        assert!(!b.is_cancelled());
        drop(b);
        let c = PrepareGuard::acquire();
        assert!(!c.is_cancelled());
        c.cancel();
        assert!(c.is_cancelled(), "cancel() invalidates own prepare");
        drop(c);
        // cancel 后让位:新任务正常
        let d = PrepareGuard::acquire();
        assert!(!d.is_cancelled());
        drop(d);
    }

    #[test]
    fn prepare_guard_cancel_does_not_alias_next_generation() {
        let _serial = crate::media::test_lock();
        let a = PrepareGuard::acquire();
        a.cancel();
        assert!(a.is_cancelled());
        let b = PrepareGuard::acquire();
        assert!(!b.is_cancelled());
        // 被 cancel 的旧 guard 在 Drop 时不得把新任务的代号清掉
        drop(a);
        assert!(!b.is_cancelled());
        drop(b);
    }

    // ---------- LOCAL 分支(端到端,不走网络) ----------

    #[tokio::test]
    async fn prepare_local_song_registers_and_returns_local_url() {
        let _serial = crate::media::test_lock(); // 全局白名单状态互斥
        let dir = crate::media::unique_temp_dir("prepare-local");
        let file = dir.join("海阔天空.flac");
        std::fs::write(&file, b"fake-audio").unwrap();

        let song = json!({
            "id": "local-1",
            "source": "LOCAL",
            "localPath": file.to_string_lossy(),
        });
        let settings = json!({"neteaseQuality": "exhigh"});
        // 进度回调是 &(dyn Fn):测试用 Mutex 收集(Fn 只能共享借用)
        let progress_events = std::sync::Mutex::new(Vec::<Value>::new());
        let events_ref = &progress_events;
        let result = prepare_audio(&settings, &song, false, Some(&move |p: Value| {
            events_ref.lock().unwrap().push(p);
        }))
        .await
        .expect("LOCAL prepare should succeed");

        // 字段名与 TS PreparedAudio 一致:url + cachePath + quality(本地文件)
        assert_eq!(
            result["url"],
            json!(format!("bmedia://local/?path={}", percent_encode_component(&file.to_string_lossy())))
        );
        assert_eq!(result["cachePath"], json!(file.to_string_lossy()));
        assert_eq!(result["quality"], json!("本地文件"));
        assert!(result.get("preview").is_none());
        assert!(result.get("isFragmented").is_none());
        // LOCAL 分支不发进度(TS 对应行为)
        assert!(
            progress_events.lock().unwrap().is_empty(),
            "LOCAL branch emits no progress"
        );
        // 播放即登记:bmedia://local 白名单放行
        assert!(cache::is_local_allowed(&file));

        // 文件不存在的 LOCAL 歌曲 → unsupported song(TS 穿透行为)
        let ghost = json!({"id": "local-2", "source": "LOCAL", "localPath": dir.join("ghost.mp3")});
        let err = prepare_audio(&settings, &ghost, false, None)
            .await
            .expect_err("missing file must fail");
        assert_eq!(err, "unsupported song");
        // localPath 缺失 → unsupported song
        let no_path = json!({"id": "local-3", "source": "LOCAL"});
        assert_eq!(
            prepare_audio(&settings, &no_path, false, None).await.unwrap_err(),
            "unsupported song"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------- 分支派发 ----------

    #[tokio::test]
    async fn prepare_unsupported_source_errors() {
        // 全局抢占计数器与其它 prepare 测试互斥
        let _serial = crate::media::test_lock();
        // QISHUI 缺 qishuiId → 穿透到 unsupported song(不发网络请求)
        let song = json!({"id": "qs-1", "source": "QISHUI"});
        let settings = json!({});
        assert_eq!(
            prepare_audio(&settings, &song, false, None).await.unwrap_err(),
            "unsupported song"
        );
        // NETEASE 但缺 neteaseId → unsupported song
        let song = json!({"id": "x", "source": "NETEASE"});
        assert_eq!(
            prepare_audio(&settings, &song, false, None).await.unwrap_err(),
            "unsupported song"
        );
        // BILIBILI 但 bvid/id 均缺失 → unsupported song(不触网)
        let song = json!({"id": "", "source": "BILIBILI"});
        assert_eq!(
            prepare_audio(&settings, &song, false, None).await.unwrap_err(),
            "unsupported song"
        );
    }

    // ---------- 直连网易云实测(真实网络) ----------

    /// 真实取流:347230(Beyond《海阔天空》)。
    /// 依赖外网可达 music.163.com;断网环境下此用例会失败,属预期。
    #[tokio::test]
    async fn live_netease_prepare_song_347230() {
        // 全局抢占计数器与其它 prepare 测试互斥
        let _serial = crate::media::test_lock();
        let song = json!({
            "id": "ne-347230",
            "source": "NETEASE",
            "neteaseId": 347230,
            "title": "海阔天空",
        });
        // settings 缺 neteaseQuality → 默认 exhigh(顺带覆盖默认档位路径)
        let settings = json!({});
        let progress_events = std::sync::Mutex::new(Vec::<Value>::new());
        let events_ref = &progress_events;
        let result = prepare_audio(&settings, &song, false, Some(&move |p: Value| {
            events_ref.lock().unwrap().push(p);
        }))
        .await
        ;
        let result = match result {
            Ok(v) => v,
            Err(e) => {
                // 网易云 -462 风控是外部因素(该 IP/匿名会话被要求验证),
                // 不是移植缺陷:此时跳过而不是判失败
                if e == "netease-no-source"
                    && crate::api::netease::is_risk_control_active().await
                {
                    eprintln!("[skip] 网易云风控(-462)生效,跳过该真机用例");
                    return;
                }
                panic!("live netease prepare failed: {e}")
            }
        };

        let url = result["url"].as_str().expect("url field");
        // 网易云 CDN 会下发 http 或 https 直链,TS 统一包代理(不做混合内容升级)
        assert!(
            url.starts_with("bmedia://proxy/?url=http%3A%2F%2F")
                || url.starts_with("bmedia://proxy/?url=https%3A%2F%2F"),
            "unexpected url form: {url}"
        );
        assert!(
            !url.contains("referer"),
            "netease branch must not embed referer (TS 452): {url}"
        );
        let quality = result["quality"].as_str().unwrap_or_default();
        assert!(!quality.is_empty(), "quality must be non-empty");
        // preview 与「试听」前缀必须一致(TS:quality = (trial ? '试听 ' : '') + levelText)
        let preview = result["preview"].as_bool().unwrap_or(false);
        assert_eq!(
            preview,
            quality.starts_with("试听 "),
            "preview flag and 试听 prefix must agree: quality={quality}"
        );
        // NETEASE 分支只发 resolving 进度(TS 433)
        assert_eq!(
            progress_events.into_inner().unwrap(),
            vec![json!({ "stage": "resolving" })]
        );
        eprintln!("[live] url={url}");
        eprintln!("[live] quality={quality} preview={preview}");
    }
}
