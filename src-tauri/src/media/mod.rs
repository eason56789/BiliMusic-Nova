//! bmedia:// 自定义协议 + 音频缓存治理
//! (Electron `src/main/audio.ts` 协议部分与 `src/main/audioCache.ts` 的 Rust 移植)。
//!
//! # wire-up(在 lib.rs,由后续阶段完成)
//!
//! 1. setup 阶段初始化缓存目录:
//!    ```ignore
//!    media::cache::init(app.path().app_data_dir()?)?;
//!    ```
//! 2. 注册协议(响应体为一次性缓冲,tauri 2.13 自定义协议不支持流式 Body):
//!    ```ignore
//!    .register_asynchronous_uri_scheme_protocol("bmedia", |_ctx, request, responder| {
//!        tauri::async_runtime::spawn(async move {
//!            responder.respond(media::handle_bmedia(request).await);
//!        });
//!    })
//!    ```
//! 3. prepareAudio 阶段:
//!    - 播放过的本地文件调用 [`cache::register_local_path`];
//!    - 安装下载目录 + 库中 LOCAL 歌曲的放行谓词 [`cache::set_local_allow_hook`]。

pub mod cache;
pub mod prepare;
pub mod protocol;

pub use cache::{
    cache_dir, clear_cache, init, is_local_allowed, prune_cache, prune_cache_dir,
    register_local_path, set_local_allow_hook, LocalAllowHook, AUDIO_CACHE_MAX_BYTES,
};
pub use prepare::{prepare_audio, prepare_audio_ipc, PrepareGuard};
pub use protocol::{cover_proxy_url, handle_bmedia, is_allowed_proxy_target, PROXY_HOST_SUFFIXES};

// ---- 以下仅供单测(测试共享全局状态,需互斥) ----

#[cfg(test)]
pub(crate) static TEST_SERIALIZATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_SERIALIZATION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
pub(crate) fn unique_temp_dir(label: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "bilimusic-media-test-{}-{}-{}",
        label,
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}
