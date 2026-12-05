//! 备份与恢复(`app:backupCreate` / `app:restoreBackup`,TS `ipc.ts:2133-2270`)。
//!
//! 备份包结构(与 Electron 版完全一致,两边互认):
//! ```text
//! library.json          # 曲库/设置/歌单/最近播放(downloadedIds 等)
//! manifest.json         # {app, platform, exportedAt, audioCount}
//! downloads/<歌名>.<ext> # 已下载音频(仅 status=completed 且有文件的)
//! ```
//! Electron 用 `tar -a`(bsdtar 按扩展名识别)打包,这里改 zip crate 直接写,
//! 产物同为标准 zip,恢复时两边都不依赖外部命令。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// 恢复前回滚点后缀(TS `library.json.restore-bak`)。
const ROLLBACK_SUFFIX: &str = ".restore-bak";

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 当前 UTC 日期 `YYYY-MM-DD`(TS `new Date().toISOString().slice(0,10)`)。
fn today_utc() -> String {
    let days = now_ms().div_euclid(86_400_000);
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

/// 已完成的下载文件(去重,按 library 中的记录顺序)。
fn completed_download_files() -> Vec<PathBuf> {
    let lib = crate::store::get_library();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let Some(list) = lib.get("downloads").and_then(Value::as_array) else {
        return out;
    };
    for d in list {
        if d.get("status").and_then(Value::as_str) != Some("completed") {
            continue;
        }
        let Some(fp) = d.get("filePath").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let p = PathBuf::from(fp);
        if !p.is_file() || !seen.insert(p.clone()) {
            continue;
        }
        out.push(p);
    }
    out
}

/// 同目录下避免重名的文件名(TS 的 `_1` / ` (1)` 两套规则分别对应备份/恢复)。
fn unique_archive_name(used: &mut std::collections::HashSet<String>, raw: &str) -> String {
    if used.insert(raw.to_string()) {
        return raw.to_string();
    }
    let mut i = 1;
    loop {
        let name = match raw.rfind('.') {
            Some(idx) if idx > 0 => format!("{}_{}{}", &raw[..idx], i, &raw[idx..]),
            _ => format!("{raw}_{i}"),
        };
        if used.insert(name.clone()) {
            return name;
        }
        i += 1;
    }
}

/// 逐个文件写入 zip;`prefix` 是包内目录(空 = 根)。
fn add_file(
    zip: &mut zip::ZipWriter<std::fs::File>,
    archive_name: &str,
    source: &Path,
) -> Result<(), String> {
    let opts: zip::write::SimpleFileOptions = Default::default();
    zip.start_file(archive_name, opts)
        .map_err(|e| format!("写入备份失败: {e}"))?;
    let mut f = std::fs::File::open(source).map_err(|e| format!("读取 {} 失败: {e}", source.display()))?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取 {} 失败: {e}", source.display()))?;
        if n == 0 {
            break;
        }
        zip.write_all(&buf[..n]).map_err(|e| format!("写入备份失败: {e}"))?;
    }
    Ok(())
}

fn add_bytes(
    zip: &mut zip::ZipWriter<std::fs::File>,
    archive_name: &str,
    data: &[u8],
) -> Result<(), String> {
    let opts: zip::write::SimpleFileOptions = Default::default();
    zip.start_file(archive_name, opts)
        .map_err(|e| format!("写入备份失败: {e}"))?;
    zip.write_all(data).map_err(|e| format!("写入备份失败: {e}"))
}

/// `app:backupCreate()` → `ok({path, audioCount})` / `err`。
///
/// `dest` 由对话框选定;取消由调用方转成 `已取消`。
pub fn create_backup(dest: &Path) -> Result<Value, String> {
    // 先把内存数据落盘,确保备份是最新状态
    crate::store::save_now();

    let lib_path = crate::store::library_path().ok_or_else(|| "库文件路径未初始化".to_string())?;
    if !lib_path.is_file() {
        return Err("库文件不存在".to_string());
    }

    let audio_files = completed_download_files();

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
    }

    let file = std::fs::File::create(dest).map_err(|e| format!("创建备份文件失败: {e}"))?;
    let mut zip = zip::ZipWriter::new(file);

    add_file(&mut zip, "library.json", &lib_path)?;

    let manifest = json!({
        "app": "BiliMusic",
        "platform": "desktop",
        "exportedAt": iso_now(),
        "audioCount": audio_files.len(),
    });
    let manifest_text = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
    add_bytes(&mut zip, "manifest.json", &manifest_text)?;

    let mut used = std::collections::HashSet::new();
    for f in &audio_files {
        let raw = f
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "audio".to_string());
        let name = unique_archive_name(&mut used, &raw);
        add_file(&mut zip, &format!("downloads/{name}"), f)?;
    }

    zip.finish().map_err(|e| format!("完成备份失败: {e}"))?;

    Ok(json!({
        "ok": true,
        "data": { "path": dest.to_string_lossy(), "audioCount": audio_files.len() }
    }))
}

/// `new Date().toISOString()` 的近似(本地实现,不引 chrono)。
fn iso_now() -> String {
    let ms = now_ms();
    let days = ms.div_euclid(86_400_000);
    let secs = (ms.rem_euclid(86_400_000)) / 1000;
    let date = today_utc_from_days(days);
    format!(
        "{date}T{:02}:{:02}:{:02}.{:03}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60,
        ms % 1000
    )
}

fn today_utc_from_days(days: i64) -> String {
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

/// 恢复过程中往当前下载目录落文件:`name` 冲突时追加 ` (n)`(TS 恢复分支规则)。
fn copy_with_suffix(src: &Path, dir: &Path, name: &str) -> Result<(), String> {
    let mut candidate = name.to_string();
    let mut i = 1;
    while dir.join(&candidate).exists() {
        candidate = match name.rfind('.') {
            Some(idx) if idx > 0 => format!("{} ({}){}", &name[..idx], i, &name[idx..]),
            _ => format!("{name} ({i})"),
        };
        i += 1;
    }
    std::fs::copy(src, dir.join(&candidate))
        .map(|_| ())
        .map_err(|e| format!("写入下载目录失败: {e}"))
}

/// `app:restoreBackup(src)` → `ok({message})` / `err`。
///
/// 成功时调用方需要重启应用(内存数据已失效),命令层在返回响应后延迟重启。
pub fn restore_backup(src: &Path) -> Result<Value, String> {
    let lib_path = crate::store::library_path().ok_or_else(|| "库文件路径未初始化".to_string())?;

    let file = std::fs::File::open(src).map_err(|e| format!("打开备份文件失败: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("不是有效的压缩包: {e}"))?;

    let tmp = std::env::temp_dir().join(format!("bilimusic-restore-{}", now_ms()));
    std::fs::create_dir_all(&tmp).map_err(|e| format!("创建临时目录失败: {e}"))?;

    // 解包(限制路径,防 zip-slip)
    let mut extract_err: Option<String> = None;
    for i in 0..archive.len() {
        let mut entry = match archive.by_index(i) {
            Ok(e) => e,
            Err(e) => {
                extract_err = Some(format!("解包失败: {e}"));
                break;
            }
        };
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let out = tmp.join(&rel);
        if entry.is_dir() {
            let _ = std::fs::create_dir_all(&out);
            continue;
        }
        if let Some(parent) = out.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::File::create(&out) {
            Ok(mut f) => {
                let mut buf = [0u8; 64 * 1024];
                loop {
                    match entry.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Err(e) = f.write_all(&buf[..n]) {
                                extract_err = Some(format!("写入临时文件失败: {e}"));
                                break;
                            }
                        }
                        Err(e) => {
                            extract_err = Some(format!("解包失败: {e}"));
                            break;
                        }
                    }
                }
            }
            Err(e) => extract_err = Some(format!("写入临时文件失败: {e}")),
        }
        if extract_err.is_some() {
            break;
        }
    }
    let result = finish_restore(&tmp, &lib_path);
    let _ = std::fs::remove_dir_all(&tmp);
    if let Some(e) = extract_err {
        return Err(e);
    }
    result
}

fn finish_restore(tmp: &Path, lib_path: &Path) -> Result<Value, String> {
    let backup_lib_path = tmp.join("library.json");
    if !backup_lib_path.is_file() {
        return Err("备份文件不完整(缺少 library.json)".to_string());
    }
    let text = std::fs::read_to_string(&backup_lib_path)
        .map_err(|_| "备份文件损坏(library.json 无法读取)".to_string())?;
    let mut backup_lib: Value = serde_json::from_str(&text)
        .map_err(|_| "备份文件损坏(library.json 无法解析)".to_string())?;
    let valid = backup_lib.get("songs").is_some() && backup_lib.get("playlists").is_some();
    if !valid || !backup_lib.is_object() {
        return Err("这不是有效的 BiliMusic 备份文件".to_string());
    }

    // 回滚点:替换前先备份当前库文件
    let rollback = PathBuf::from(format!("{}{ROLLBACK_SUFFIX}", lib_path.display()));
    if lib_path.is_file() {
        std::fs::copy(lib_path, &rollback).map_err(|e| format!("创建回滚点失败: {e}"))?;
    }

    let current_download_dir = crate::store::get_settings()
        .get("downloadDir")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var("USERPROFILE")
                .map(|h| PathBuf::from(h).join("Music").join("BiliMusic"))
                .unwrap_or_else(|_| PathBuf::from("BiliMusic"))
        });

    let write_backup_lib = |lib: &Value| -> Result<(), String> {
        let text = serde_json::to_string(lib).map_err(|e| format!("序列化失败: {e}"))?;
        std::fs::write(lib_path, text).map_err(|e| format!("写入库文件失败: {e}"))
    };

    if let Err(e) = std::fs::copy(&backup_lib_path, lib_path) {
        return Err(format!("写入库文件失败: {e}"));
    }

    // 恢复的音频复制到当前下载目录(保留当前机器的目录设置)
    let mut restored = 0usize;
    let dl_dir = tmp.join("downloads");
    if dl_dir.is_dir() {
        if let Err(e) = std::fs::create_dir_all(&current_download_dir) {
            // 失败回滚
            if rollback.is_file() {
                let _ = std::fs::copy(&rollback, lib_path);
            }
            return Err(format!("创建下载目录失败: {e}"));
        }
        let entries = match std::fs::read_dir(&dl_dir) {
            Ok(e) => e,
            Err(e) => {
                if rollback.is_file() {
                    let _ = std::fs::copy(&rollback, lib_path);
                }
                return Err(format!("读取备份音频失败: {e}"));
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            // 同名文件不静默覆盖:追加 (n) 序号
            if copy_with_suffix(&path, &current_download_dir, &name).is_err() {
                continue;
            }
            restored += 1;
        }
    }

    // 修回下载目录为本机当前值,再落盘
    if let Some(obj) = backup_lib.as_object_mut() {
        let settings = obj
            .entry("settings")
            .or_insert_with(|| json!({}));
        if let Some(s) = settings.as_object_mut() {
            s.insert(
                "downloadDir".to_string(),
                Value::String(current_download_dir.to_string_lossy().to_string()),
            );
        }
    }
    if let Err(e) = write_backup_lib(&backup_lib) {
        if rollback.is_file() {
            let _ = std::fs::copy(&rollback, lib_path);
        }
        return Err(e);
    }
    let _ = std::fs::remove_file(&rollback);

    Ok(json!({
        "ok": true,
        "data": {
            "message": if restored > 0 {
                format!("恢复完成,已还原 {restored} 首已下载歌曲")
            } else {
                "恢复完成".to_string()
            }
        }
    }))
}

/// 默认文件名 `BiliMusic-备份-YYYY-MM-DD.zip`。
pub fn default_backup_name() -> String {
    format!("BiliMusic-备份-{}.zip", today_utc())
}
