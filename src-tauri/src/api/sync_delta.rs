//! 歌单同步增量计算(纯函数,精确移植 Electron 端 `src/main/syncDelta.ts`)。
//!
//! 语义(与 TS 注释逐条对应):
//! - `synced_ids` 是上次同步拉到的远端歌曲快照;
//! - 完整同步:快照里存在、远端已消失的 → 移除;不在快照里的(手动加入的)→ 永远保留;
//! - 顺序以远端为准,手动额外加入的(不在旧快照、远端也没有)整体留在末尾;
//! - `fetch_complete=false`(拉取出错/未登录)→ 只增不删,快照也不动。
//!
//! 对拍:`tests/import_duipai.rs` 用 esbuild 打包的 TS 原实现喂 12 组输入,
//! 断言 Rust 输出与 TS `JSON.stringify(computeSyncPlan(...))` 一致。

use std::collections::HashSet;

/// TS `SyncPlan`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPlan {
    /// 同步后的歌单 songIds
    pub song_ids: Vec<String>,
    /// 同步后的新快照(远端 ids);不完整拉取时保持旧快照
    pub synced_ids: Vec<String>,
    /// 新增进入歌单的数量
    pub added: usize,
    /// 移除的数量(已消失的远端歌曲)
    pub removed: usize,
}

/// TS `computeSyncPlan(currentIds, prevSyncedIds, remoteIds, fetchComplete)`。
///
/// 逐行对照 TS 实现,注意 `removed` 用 `nextSet` 判定(即"本地有、同步结果里没有"),
/// 而不是"远端有快照但远端已删"。重复 id 的计数语义同样与 TS 一致(按数组元素计)。
pub fn compute_sync_plan(
    current_ids: &[String],
    prev_synced_ids: &[String],
    remote_ids: &[String],
    fetch_complete: bool,
) -> SyncPlan {
    let remote: HashSet<&String> = remote_ids.iter().collect();

    if !fetch_complete {
        let current: HashSet<&String> = current_ids.iter().collect();
        let additions: Vec<String> = remote_ids
            .iter()
            .filter(|id| !current.contains(id))
            .cloned()
            .collect();
        let mut song_ids = current_ids.to_vec();
        song_ids.extend(additions.iter().cloned());
        return SyncPlan {
            song_ids,
            synced_ids: prev_synced_ids.to_vec(),
            added: additions.len(),
            removed: 0,
        };
    }

    let prev: HashSet<&String> = prev_synced_ids.iter().collect();
    let current: HashSet<&String> = current_ids.iter().collect();
    // 顺序以远端为准,手动额外加入的整体接在末尾(TS 注释:既不丢手动加的歌,
    // 也不打乱源歌单顺序)
    let manual_only: Vec<String> = current_ids
        .iter()
        .filter(|id| !prev.contains(id) && !remote.contains(id))
        .cloned()
        .collect();
    let mut next_ids = remote_ids.to_vec();
    next_ids.extend(manual_only);
    let next_set: HashSet<&String> = next_ids.iter().collect();
    let additions = remote_ids
        .iter()
        .filter(|id| !current.contains(id))
        .count();
    let removed = current_ids
        .iter()
        .filter(|id| !next_set.contains(id))
        .count();
    SyncPlan {
        song_ids: next_ids,
        synced_ids: remote_ids.to_vec(),
        added: additions,
        removed,
    }
}

/// 便捷:从 `Value` 数组取字符串 id(非字符串/缺失跳过),供 ipc 层调用。
pub fn string_ids(list: &[serde_json::Value]) -> Vec<String> {
    list.iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// 与 `tests/import_duipai.rs` 的 esbuild 向量同一组用例(此处只跑核心语义)。
    #[test]
    fn complete_sync_keeps_manual_songs_at_tail() {
        let plan = compute_sync_plan(&v(&["a", "b", "m1"]), &v(&["a", "b"]), &v(&["a", "c"]), true);
        assert_eq!(plan.song_ids, v(&["a", "c", "m1"]));
        assert_eq!(plan.synced_ids, v(&["a", "c"]));
        assert_eq!(plan.added, 1);
        assert_eq!(plan.removed, 1);
    }

    #[test]
    fn incomplete_sync_only_adds() {
        let plan = compute_sync_plan(&v(&["a", "b", "m1"]), &v(&["a", "b"]), &v(&["a", "b", "z"]), false);
        assert_eq!(plan.song_ids, v(&["a", "b", "m1", "z"]));
        assert_eq!(plan.synced_ids, v(&["a", "b"]));
        assert_eq!(plan.added, 1);
        assert_eq!(plan.removed, 0);
    }
}
