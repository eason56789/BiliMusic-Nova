//! 音频缓存目录治理 + bmedia://local 路径白名单的全局状态。
//!
//! 对应 Electron `src/main/audio.ts` 的 initAudio / registerLocalPath /
//! isLocalPathAllowed / pruneAudioCache / clearAudioCache,以及
//! `src/main/audioCache.ts` 的淘汰实现(512MB,mtime 从旧到新删,容忍占用文件)。
//!
//! 本模块刻意不依赖 tauri(AppHandle):全局状态用 `OnceLock<Mutex<…>>` 承载,
//! 由 lib.rs 在 setup 阶段传入 app_data_dir 调用 [`init`]。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// 音频缓存总容量上限(默认 512MB,超出后按最久未使用淘汰;
/// 对应 audioCache.ts 的 `AUDIO_CACHE_MAX_BYTES = 512 * 1024 * 1024`)。
pub const AUDIO_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// 本地路径白名单的扩展谓词(由 prepare/库模块安装,替代 Electron 版里对 store 的两处读取):
/// - `settings.downloadDir` 子树(下载目录)
/// - 库中登记的本地歌曲(`source === 'LOCAL'` 的 `localPath`,含历史会话/恢复备份进来的)
///
/// 入参是已经 [`resolve_path`] 归一化的路径,返回 true 即放行。
pub type LocalAllowHook = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

#[derive(Default)]
struct CacheState {
    /// 播放缓存目录(= app_data_dir/cache/audio,init 时创建)
    cache_dir: Option<PathBuf>,
    /// prepareAudio 播放过的本地文件(运行时登记,对应 audio.ts allowedLocalPaths)
    registered_local_paths: HashSet<PathBuf>,
    /// 下载目录 + 库中 LOCAL 歌曲的放行谓词
    extra_allow_hook: Option<LocalAllowHook>,
}

static STATE: OnceLock<Mutex<CacheState>> = OnceLock::new();

fn state() -> &'static Mutex<CacheState> {
    STATE.get_or_init(|| Mutex::new(CacheState::default()))
}

fn lock_state() -> MutexGuard<'static, CacheState> {
    // 测试里 panic 会毒化锁:直接取回内部数据,避免一次失败导致后续测试连锁失败
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 初始化缓存目录(对应 audio.ts initAudio):
/// `app_data_dir/cache/audio`,不存在则递归创建。
/// 返回最终缓存目录路径,便于日志与 wire-up 阶段使用。
pub fn init(app_data_dir: PathBuf) -> std::io::Result<PathBuf> {
    let dir = app_data_dir.join("cache").join("audio");
    std::fs::create_dir_all(&dir)?;
    lock_state().cache_dir = Some(dir.clone());
    Ok(dir)
}

/// 当前缓存目录(对应 audio.ts getCacheDir;未 init 时为 None)。
pub fn cache_dir() -> Option<PathBuf> {
    lock_state().cache_dir.clone()
}

/// 登记一个可被 bmedia://local 读取的本地路径
/// (对应 audio.ts registerLocalPath:播放即登记,非法路径忽略)。
pub fn register_local_path(p: impl AsRef<Path>) {
    let resolved = resolve_path(p.as_ref());
    if resolved.as_os_str().is_empty() {
        return;
    }
    lock_state().registered_local_paths.insert(resolved);
}

/// 安装/移除白名单扩展谓词(下载目录 + 库中 LOCAL 歌曲规则)。
pub fn set_local_allow_hook(hook: Option<LocalAllowHook>) {
    lock_state().extra_allow_hook = hook;
}

/// bmedia://local 可读取的路径白名单(对应 audio.ts isLocalPathAllowed;
/// 主进程侧维护,渲染层无法注入):
/// 1) 播放缓存目录 2) 下载目录(hook)3) prepareAudio 播放过的本地歌曲(登记表)
/// 4) 库中登记的本地歌曲(hook)。
/// 不再按扩展名放行全盘文件。
pub fn is_local_allowed(p: impl AsRef<Path>) -> bool {
    let state = lock_state();
    let rp = resolve_path(p.as_ref());
    is_local_allowed_with(&state, &rp)
}

fn is_local_allowed_with(state: &CacheState, rp: &Path) -> bool {
    if let Some(dir) = &state.cache_dir {
        // rp === dir 或位于 dir 子树内。
        // Path::starts_with 是组件级前缀比较:cache/audio2 不会冒充 cache/audio。
        if rp.starts_with(dir) {
            return true;
        }
    }
    if state.registered_local_paths.contains(rp) {
        return true;
    }
    if let Some(hook) = &state.extra_allow_hook {
        if hook(rp) {
            return true;
        }
    }
    false
}

/// Node `path.resolve` 的尽力等价:相对路径补 cwd,词法折叠 `.`/`..`。
///
/// 刻意不用 `std::fs::canonicalize`:Windows 下它会返回 `\\?\C:\…` 且跟随符号链接,
/// 与 store/前端传来的普通路径字符串对不上,比较必然失配。
pub(crate) fn resolve_path(p: &Path) -> PathBuf {
    let absolute = if p.is_absolute() {
        p.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(p),
            Err(_) => p.to_path_buf(),
        }
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // pop 在到达根目录时返回 false 并保持不变(等价 Node resolve 的行为)
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// ================= 容量治理(audioCache.ts) =================

struct Entry {
    path: PathBuf,
    size: u64,
    mtime_ms: u128,
}

/// 把当前缓存目录压回上限以内(对应 audio.ts pruneAudioCache)。
/// 返回删除的文件数,便于打日志。
pub async fn prune_cache() -> usize {
    let dir = lock_state().cache_dir.clone().unwrap_or_default();
    prune_cache_dir(&dir, AUDIO_CACHE_MAX_BYTES).await
}

/// 把 dir 压到 max_bytes 以内:按 mtime 从旧到新删,直到总量 <= max_bytes
/// (对应 audioCache.ts pruneAudioCacheDir)。dir 为空时返回 0。
pub async fn prune_cache_dir(dir: &Path, max_bytes: u64) -> usize {
    if dir.as_os_str().is_empty() {
        return 0;
    }
    let dir = dir.to_path_buf();
    // tokio 未启用 fs feature(Cargo.toml 冻结):用 spawn_blocking 包 std::fs
    tokio::task::spawn_blocking(move || prune_cache_dir_sync(&dir, max_bytes))
        .await
        .unwrap_or(0)
}

fn prune_cache_dir_sync(dir: &Path, max_bytes: u64) -> usize {
    let read_dir = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            eprintln!("[AudioCache] read cache dir error {e}");
            return 0;
        }
    };
    let mut entries: Vec<Entry> = Vec::new();
    for item in read_dir.flatten() {
        let path = item.path();
        // 逐条目容错:stat 失败(刚被删/无权限)跳过该条
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_file() {
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                entries.push(Entry {
                    path,
                    size: meta.len(),
                    mtime_ms,
                });
            }
        }
    }
    let mut total: u64 = entries.iter().map(|e| e.size).sum();
    if total <= max_bytes {
        return 0;
    }
    entries.sort_by_key(|e| e.mtime_ms);
    let mut removed = 0usize;
    for entry in &entries {
        if total <= max_bytes {
            break;
        }
        // 正在播放的文件在 Windows 上被占用,unlink 会失败:逐文件吞掉异常跳过,
        // 不能因为一个被占用的文件就中断整体清理,等下一轮再收。
        if std::fs::remove_file(&entry.path).is_ok() {
            total -= entry.size;
            removed += 1;
        }
    }
    removed
}

/// 清空缓存目录(对应 audio.ts clearAudioCache)。返回删除的文件数;
/// 单个文件被占用不应中断整体清理。
pub async fn clear_cache() -> usize {
    let dir = match lock_state().cache_dir.clone() {
        Some(d) => d,
        None => return 0, // TS: readdirSync('') 抛错 → 返回 0
    };
    tokio::task::spawn_blocking(move || clear_cache_dir_sync(&dir))
        .await
        .unwrap_or(0)
}

fn clear_cache_dir_sync(dir: &Path) -> usize {
    let read_dir = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            eprintln!("[Audio] read cache dir error {e}");
            return 0;
        }
    };
    let mut count = 0usize;
    for item in read_dir.flatten() {
        let path = item.path();
        // 逐文件容错:目录与被占用文件 unlink 失败仅跳过并记日志
        match std::fs::remove_file(&path) {
            Ok(()) => count += 1,
            Err(e) => eprintln!("[Audio] skip locked file {} {e}", path.display()),
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{test_lock, unique_temp_dir};

    #[test]
    fn prune_deletes_oldest_first_until_under_limit() {
        let _guard = test_lock();
        let dir = unique_temp_dir("prune");
        let a = dir.join("a.m4s");
        std::fs::write(&a, vec![0u8; 600]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        let b = dir.join("b.m4s");
        std::fs::write(&b, vec![0u8; 600]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        let c = dir.join("c.m4s");
        std::fs::write(&c, vec![0u8; 600]).unwrap();

        // 总量 1800 > 1024:按 mtime 从旧到新删 a、b(共 1200),剩 c 600 <= 1024
        let removed = prune_cache_dir_sync(&dir, 1024);
        assert_eq!(removed, 2);
        assert!(!a.exists());
        assert!(!b.exists());
        assert!(c.exists());

        // 已在限额内 → 不再删除
        assert_eq!(prune_cache_dir_sync(&dir, 1024), 0);
        assert!(c.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_noop_when_within_limit_or_empty_dir() {
        let _guard = test_lock();
        let dir = unique_temp_dir("prune-ok");
        std::fs::write(dir.join("small.m4s"), vec![0u8; 10]).unwrap();
        assert_eq!(prune_cache_dir_sync(&dir, AUDIO_CACHE_MAX_BYTES), 0);
        assert!(dir.join("small.m4s").exists());
        // 空目录/不存在目录 → 0
        assert_eq!(prune_cache_dir_sync(&unique_temp_dir("prune-empty"), 1024), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_path_collapses_dotdot_and_normalizes_separators() {
        // 相对路径按组件折叠;仅做词法处理,不做 canonicalize(见 resolve_path 文档)
        let base = resolve_path(Path::new("a/b/../c"));
        assert!(base.ends_with("a/c"), "got {}", base.display());
        // Windows 下正反斜杠混用归一为一致表示(组件级比较天然支持,
        // 这里验证 resolve_path 的重建结果)
        #[cfg(windows)]
        {
            let mixed = resolve_path(Path::new("a/b\\c"));
            let plain = resolve_path(Path::new("a/b/c"));
            assert_eq!(mixed, plain);
        }
    }

    #[tokio::test]
    async fn clear_cache_removes_files_and_skips_dirs() {
        let _guard = test_lock();
        let app_data = unique_temp_dir("clear");
        let cache_root = init(app_data.clone()).unwrap();
        std::fs::write(cache_root.join("a.m4s"), b"aa").unwrap();
        std::fs::write(cache_root.join("b.m4s"), b"bb").unwrap();
        std::fs::create_dir(cache_root.join("subdir")).unwrap();

        // 目录 unlink 失败被跳过(与 TS unlinkSync 行为一致),文件全部删除
        assert_eq!(clear_cache().await, 2);
        assert!(!cache_root.join("a.m4s").exists());
        assert!(!cache_root.join("b.m4s").exists());
        assert!(cache_root.join("subdir").exists());

        let _ = std::fs::remove_dir_all(&app_data);
    }

    #[tokio::test]
    async fn clear_cache_on_empty_dir_returns_zero() {
        let _guard = test_lock();
        let app_data = unique_temp_dir("clear-empty");
        init(app_data.clone()).unwrap();
        assert_eq!(clear_cache().await, 0);
        assert_eq!(clear_cache().await, 0);
        let _ = std::fs::remove_dir_all(&app_data);
    }
}
