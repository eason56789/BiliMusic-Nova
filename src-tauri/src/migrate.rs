//! 从旧版 `BiliMusic` 数据目录迁移到新目录(`BiliMusic Nova` 更名时引入)。
//!
//! ## 为什么需要它
//!
//! Tauri 的应用数据目录由 `identifier` 决定。应用改名为 BiliMusic Nova 后
//! identifier 从 `BiliMusic` 变成 `BiliMusicNova`,目录随之从
//! `%APPDATA%/BiliMusic` 变成 `%APPDATA%/BiliMusicNova`——老用户的曲库、歌单、
//! 设置、缓存全都留在了旧目录里,**界面看起来就像曲库被清空了**。
//!
//! ## 规则(务必保守)
//!
//! - **只在首次启动迁移**:搬完在新目录写 `.migrated-from-bilimusic` 标记;
//!   之后启动一律跳过,不会把用户在新版里的改动覆盖回旧状态。
//! - **新目录已有数据则完全不动**:宁可让用户看到空数据并手动恢复,也不能
//!   覆盖他可能已经在新版里积累的内容。
//! - **只复制不删除**:旧目录原样保留,用户想回退或对比时数据都在。
//! - 只搬真正需要的东西:`library.json`(曲库/设置/歌单)与 `cache/`(音频缓存)。
//!   旧的 WebView2/Electron 缓存目录(DIPS、Code Cache、GPUCache 等)不搬——
//!   新名字对应新的 WebView2 用户数据目录,搬过去反而可能让运行时状态错乱。

use std::path::{Path, PathBuf};

/// 新目录里的迁移完成标记。
const MARKER: &str = ".migrated-from-bilimusic";

/// 需要迁移的顶层项(相对数据目录)。
const MOVE_ITEMS: &[&str] = &["library.json", "cache"];

/// 递归复制目录(不跟随符号链接,失败即整体失败以便调用方回退)。
fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir(&from, &to)?;
        } else if ft.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// 旧数据目录:`%APPDATA%/BiliMusic`(Windows)。
///
/// 取新目录的父级再拼旧名——这样与 Tauri 的 app_data_dir 保持同一基准,
/// 不硬编码 AppData 路径(便于测试与将来换平台)。
fn legacy_data_dir(new_dir: &Path) -> Option<PathBuf> {
    let parent = new_dir.parent()?;
    let legacy = parent.join("BiliMusic");
    if legacy == new_dir {
        // identifier 相同(理论上不会走到),不做任何事
        return None;
    }
    Some(legacy)
}

/// 迁移结果,便于启动日志如实记录发生了什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// 已经迁移过(有新目录标记),跳过。
    AlreadyDone,
    /// 没有旧目录,全新安装。
    NoLegacyData,
    /// 新目录已有 library.json,不覆盖。
    NewDataPresent,
    /// 迁移成功,返回搬运的条目数。
    Migrated(usize),
    /// 失败(原因已记录),应用继续以空/现有数据启动。
    Failed(String),
}

/// 执行迁移。必须在 `store::init` **之前**调用。
pub fn migrate_legacy_data(new_dir: &Path) -> MigrationOutcome {
    if new_dir.join(MARKER).is_file() {
        return MigrationOutcome::AlreadyDone;
    }
    let Some(legacy) = legacy_data_dir(new_dir) else {
        return MigrationOutcome::NoLegacyData;
    };
    if !legacy.join("library.json").is_file() {
        return MigrationOutcome::NoLegacyData;
    }
    // 新目录已有曲库:说明用户已经在新版里用过(或手动放过数据),绝不覆盖
    if new_dir.join("library.json").is_file() {
        return MigrationOutcome::NewDataPresent;
    }

    if let Err(e) = std::fs::create_dir_all(new_dir) {
        return MigrationOutcome::Failed(format!("创建新数据目录失败: {e}"));
    }

    let mut moved = 0usize;
    for item in MOVE_ITEMS {
        let from = legacy.join(item);
        if !from.exists() {
            continue;
        }
        let to = new_dir.join(item);
        let result = if from.is_dir() {
            copy_dir(&from, &to)
        } else {
            std::fs::copy(&from, &to).map(|_| ())
        };
        match result {
            Ok(()) => moved += 1,
            Err(e) => {
                return MigrationOutcome::Failed(format!(
                    "复制 {} 失败: {e}",
                    from.display()
                ));
            }
        }
    }

    // 搬运完成后写标记:即使 library.json 缺失也不会重复尝试
    let marker = format!(
        "migrated from {}\nat {}\n",
        legacy.display(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    let _ = std::fs::write(new_dir.join(MARKER), marker);

    MigrationOutcome::Migrated(moved)
}

/// 启动时调用并把结果写进日志。
pub fn migrate_and_log(new_dir: &Path) {
    match migrate_legacy_data(new_dir) {
        MigrationOutcome::Migrated(n) => {
            eprintln!("[Migrate] 已从旧版 BiliMusic 数据目录迁移 {n} 项到 {}", new_dir.display());
        }
        MigrationOutcome::Failed(e) => {
            eprintln!("[Migrate] 迁移失败,应用将以现有数据启动: {e}");
        }
        // 其余情况无需打扰用户
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bm-migrate-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fresh_install_reports_no_legacy() {
        let root = tmp_root("fresh");
        let new_dir = root.join("BiliMusicNova");
        assert_eq!(migrate_legacy_data(&new_dir), MigrationOutcome::NoLegacyData);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrates_library_and_cache_once() {
        let root = tmp_root("copy");
        let legacy = root.join("BiliMusic");
        let new_dir = root.join("BiliMusicNova");
        std::fs::create_dir_all(legacy.join("cache").join("audio")).unwrap();
        std::fs::write(legacy.join("library.json"), r#"{"songs":[],"playlists":{}}"#).unwrap();
        std::fs::write(legacy.join("cache").join("audio").join("a.mp3"), b"audio").unwrap();

        match migrate_legacy_data(&new_dir) {
            MigrationOutcome::Migrated(n) => assert_eq!(n, 2),
            other => panic!("expected Migrated, got {other:?}"),
        }
        // 数据确实到位
        assert!(new_dir.join("library.json").is_file());
        assert!(new_dir.join("cache").join("audio").join("a.mp3").is_file());
        // 旧目录保留
        assert!(legacy.join("library.json").is_file());
        // 第二次启动跳过
        assert_eq!(migrate_legacy_data(&new_dir), MigrationOutcome::AlreadyDone);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn never_overwrites_existing_new_data() {
        let root = tmp_root("nooverwrite");
        let legacy = root.join("BiliMusic");
        let new_dir = root.join("BiliMusicNova");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(legacy.join("library.json"), r#"{"songs":["old"]}"#).unwrap();
        std::fs::write(new_dir.join("library.json"), r#"{"songs":["new"]}"#).unwrap();

        assert_eq!(migrate_legacy_data(&new_dir), MigrationOutcome::NewDataPresent);
        let kept = std::fs::read_to_string(new_dir.join("library.json")).unwrap();
        assert!(kept.contains("new"), "新目录数据必须保持不变,实际: {kept}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
